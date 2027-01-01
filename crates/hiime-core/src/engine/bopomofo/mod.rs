//! 注音輸入引擎（標準大千配置、McBopomofo 格式詞庫、Viterbi 組句）。
//!
//! 按鍵規則（沒在組字時，除注音鍵外的按鍵都原樣交給 App）：
//! - 注音鍵：放入目前音節；同類（聲母／介音／韻母）後打的覆蓋先打的。
//! - 聲調鍵（6 3 4 7）：目前音節有符號時，加上聲調完成音節；沒有符號時忽略。
//! - Space：目前音節有符號時，以一聲完成音節；音節是空的但已有讀音時，叫出游標處候選。
//!   ↓ 也可叫出候選。
//! - 完成的音節插入在游標處。詞庫查不到這個讀音時，依序：
//!   - 同一個拼寫有別的聲調：只是聲調不對，不改拼寫，退回；
//!   - 拼寫改一處或兩處（見 `Composer::correct`）後，不分聲調查得到的只有一種，而且它有這次按的聲調：
//!     改成它，聲調不變；
//!   - 其他情況退回。
//! - 退回的音節（含聲調）留在游標處，以 [`Engine::dead_code`] 標示，不算組好的句子：
//!   注音鍵丟掉它、開始新音節；聲調鍵、Space 換成這個聲調再試一次；Backspace 先刪聲調符號（一聲沒有符號，
//!   刪最後一個注音符號），之後照一般組字；其他鍵和打到一半的音節相同。
//! - Enter 送出整句；Backspace 先刪目前音節的最後一個符號，音節空了再刪游標前的讀音；
//!   Esc 清除全部；← → 在讀音間移動游標。
//! - 候選模式：數字 1–9 選第幾個候選（`Key::Select` 可選任一個），Enter 選第一個，Esc／Backspace 關閉候選，其他鍵忽略。
//!   選定的詞會固定（pin），之後組句一律保留它，直到它涵蓋的讀音被刪除或被插入切開。
//! - Tab 一律不吃。
//!
//! 自動選字：常選的詞（[`Engine::set_preferred`]）取代同一段讀音的第一名參與組句，候選清單的順序不變。
//! 它沒有固定，仍可修正。送出時以 [`Engine::take_picks`] 回報每段讀音的結果。
//!
//! 錯字修正：組句結果中每個沒有被固定的詞都是可修正的位置，候選是
//! - 同音詞：同一段讀音的其他詞，依分數取前 [`MAX_HOMOPHONES`] 個；
//! - 近音詞：把其中一個音節換成近音（聲調不同、ㄓㄔㄕ↔ㄗㄘㄙ，見 [`fuzzy`]）後查到的詞，
//!   依分數取前 [`fuzzy::MAX_NEAR_SOUND`] 個；ㄣ↔ㄥ 互換（聲調相同）查到的也是近音詞，排在後面，
//!   另外取前 [`fuzzy::MAX_NASAL`] 個。
//!
//! 套用修正就是把修正後的詞固定在原位，近音詞連讀音一起換掉；已固定的詞不修正。

mod composer;
mod dict;
pub mod fuzzy;

pub use dict::{Dictionary, USER_WORD_SCORE};
pub use fuzzy::Homophones;

use std::sync::Arc;

use super::{Alt, AltKind, Engine, EngineResponse, Fix, FixSlot, Key, Pick, Preferred};
use composer::{Composer, Symbol, daqian};
use dict::Node;

/// 每個可修正位置最多幾個同音候選（限制 AI prompt 的長度）。
pub const MAX_HOMOPHONES: usize = 8;

/// 目前音節（`composer`）的狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyllableState {
    /// 還在打，或是空的。
    Composing,
    /// 已完成但查不到、也沒有唯一改法，留著讓使用者改；`composer` 不是空的。
    Rejected { tone: Option<char> },
}

pub struct BopomofoEngine {
    dict: Dictionary,
    composer: Composer,
    state: SyllableState,
    /// 已完成的音節讀音，例：`ㄋㄧˇ`。
    readings: Vec<String>,
    /// 游標所在的讀音邊界，0..=readings.len()。
    cursor: usize,
    /// 使用者選定的詞。
    pins: Vec<Node>,
    /// 候選模式中的候選；空表示不在候選模式。
    candidates: Vec<Node>,
    /// 上一次改選前後的句子（見 [`Engine::take_reselection`]）。
    reselected: Option<(String, String)>,
    /// 用 [`Engine::apply_fixes`] 修正過的詞：修正後固定的詞，與修正前的詞和讀音（復原用）。
    fixed: Vec<(Node, String, Vec<String>)>,
    /// 常選的詞（見 [`Engine::set_preferred`]）。
    preferred: Arc<Preferred>,
    /// 送出了、還沒取出的詞（見 [`Engine::take_picks`]）。
    picks: Vec<Pick>,
}

impl BopomofoEngine {
    pub fn new(dict: Dictionary) -> Self {
        Self {
            dict,
            composer: Composer::default(),
            state: SyllableState::Composing,
            readings: Vec::new(),
            cursor: 0,
            pins: Vec::new(),
            candidates: Vec::new(),
            reselected: None,
            fixed: Vec::new(),
            preferred: Arc::default(),
            picks: Vec::new(),
        }
    }

    /// 目前的組句結果。
    fn nodes(&self) -> Vec<Node> {
        self.dict.walk(&self.readings, &self.pins, &self.preferred)
    }

    /// 送出整句：記下送出的詞並清除組字狀態（未完成的符號丟掉）。
    fn finish(&mut self) -> String {
        let nodes = self.nodes();
        self.picks.extend(self.dict.picks(&self.readings, &nodes));
        self.clear();
        nodes.into_iter().map(|n| n.phrase).collect()
    }

    /// 清除組字狀態；已送出、還沒取出的 `picks` 保留。
    fn clear(&mut self) {
        self.clear_syllable();
        self.readings.clear();
        self.cursor = 0;
        self.pins.clear();
        self.candidates.clear();
        self.reselected = None;
        self.fixed.clear();
    }

    /// 清除目前音節。
    fn clear_syllable(&mut self) {
        self.composer.clear();
        self.state = SyllableState::Composing;
    }

    /// 目前音節顯示的文字；退回的音節包含聲調。
    fn pending_text(&self) -> String {
        match self.state {
            SyllableState::Composing => self.composer.display(),
            SyllableState::Rejected { tone } => self.composer.reading(tone),
        }
    }

    /// 目前音節加上聲調後要用的讀音：查得到就照打的，否則是唯一的糾正結果；都沒有時回傳 `None`。
    fn resolve_reading(&self, tone: Option<char>) -> Option<String> {
        let typed = self.composer.reading(tone);
        if self.dict.has_reading(&typed) {
            return Some(typed);
        }
        if self.dict.has_spelling(&self.composer.display()) {
            return None;
        }
        // 合不合法不看聲調，同一個拼寫才不會因為聲調不同而改成不同的拼寫。
        let fixed = self
            .composer
            .correct(|c| self.dict.has_spelling(&c.display()))?;
        let reading = fixed.reading(tone);
        self.dict.has_reading(&reading).then_some(reading)
    }

    fn finish_syllable(&mut self, tone: Option<char>) {
        let Some(reading) = self.resolve_reading(tone) else {
            self.state = SyllableState::Rejected { tone };
            return;
        };
        self.clear_syllable();
        let at = self.cursor;
        // 插入點切開的 pin 失效；插入點之後的 pin 往後移一格。
        self.pins
            .retain(|p| !(p.start < at && at < p.start + p.len));
        for p in &mut self.pins {
            if p.start >= at {
                p.start += 1;
            }
        }
        // 修正紀錄跟著 pin 移動；被切開的不能再復原。
        self.fixed
            .retain(|(n, _, _)| !(n.start < at && at < n.start + n.len));
        for (n, _, _) in &mut self.fixed {
            if n.start >= at {
                n.start += 1;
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
        self.fixed
            .retain(|(n, _, _)| !(n.start <= at && at < n.start + n.len));
        for (n, _, _) in &mut self.fixed {
            if n.start > at {
                n.start -= 1;
            }
        }
        self.readings.remove(at);
        self.cursor -= 1;
    }

    fn select(&mut self, index: usize) {
        let Some(pin) = self.candidates.get(index).cloned() else {
            return;
        };
        let before = self.composed_text();
        self.pins
            .retain(|p| !p.overlaps(pin.start, pin.start + pin.len));
        self.pins.push(pin);
        self.candidates.clear();
        let after = self.composed_text();
        if after != before {
            self.reselected = Some((before, after));
        }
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

    /// 詞 `n` 的修正候選與換成它時的讀音：同音詞在前，再來是近音詞（只換一個音節；
    /// ㄣ／ㄥ 不分的排在最後），各自依分數排序。
    fn node_alts(&self, n: &Node) -> Vec<(Alt, Vec<String>)> {
        let readings = &self.readings[n.start..n.start + n.len];
        let mut out: Vec<(Alt, Vec<String>)> = Vec::new();
        for (p, _) in self
            .dict
            .phrases(readings)
            .iter()
            .filter(|(p, _)| *p != n.phrase)
            .take(MAX_HOMOPHONES)
        {
            let alt = Alt {
                text: p.clone(),
                kind: AltKind::Homophone,
            };
            out.push((alt, readings.to_vec()));
        }
        // 近音的兩種變化分開取，各有上限。
        let nasal = |r: &str| fuzzy::swap_nasal(r).into_iter().collect();
        self.add_near(n, &fuzzy::near_syllables, fuzzy::MAX_NEAR_SOUND, &mut out);
        self.add_near(n, &nasal, fuzzy::MAX_NASAL, &mut out);
        out
    }

    /// 把詞 `n` 的一個音節換成 `variants` 給的讀音後查到的詞加進 `out`，依分數取前 `max` 個，不重複列。
    fn add_near(
        &self,
        n: &Node,
        variants: &dyn Fn(&str) -> Vec<String>,
        max: usize,
        out: &mut Vec<(Alt, Vec<String>)>,
    ) {
        let readings = &self.readings[n.start..n.start + n.len];
        let mut near: Vec<(&String, f64, Vec<String>)> = Vec::new();
        for i in 0..readings.len() {
            for syllable in variants(&readings[i]) {
                let mut changed = readings.to_vec();
                changed[i] = syllable;
                for (p, score) in self.dict.phrases(&changed) {
                    near.push((p, *score, changed.clone()));
                }
            }
        }
        near.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut added = 0;
        for (p, _, changed) in near {
            if added == max {
                break;
            }
            if *p == n.phrase || out.iter().any(|(a, _)| a.text == *p) {
                continue;
            }
            let alt = Alt {
                text: p.clone(),
                kind: AltKind::NearHomophone,
            };
            out.push((alt, changed));
            added += 1;
        }
    }

    /// 組句結果，以及每個詞在組好句子中的字元位置。
    fn nodes_with_offsets(&self) -> Vec<(usize, Node)> {
        let mut start = 0;
        self.nodes()
            .into_iter()
            .map(|n| {
                let at = start;
                start += n.phrase.chars().count();
                (at, n)
            })
            .collect()
    }

    /// 組句結果是 `nodes` 時，游標（目前音節的插入點）在組好句子中的字元位置。
    fn caret(&self, nodes: &[Node]) -> usize {
        let mut caret = 0;
        for node in nodes {
            let chars = node.phrase.chars().count();
            if node.start + node.len <= self.cursor {
                caret += chars;
            } else if node.start < self.cursor {
                caret += (self.cursor - node.start).min(chars);
            }
        }
        caret
    }

    fn response(&self, commit: String) -> EngineResponse {
        let nodes = self.nodes();
        let caret = self.caret(&nodes);
        let mut preedit: String = nodes.into_iter().map(|n| n.phrase).collect();
        let composing = self.pending_text();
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
                Some(Symbol::Phone(p)) => {
                    if self.state != SyllableState::Composing {
                        self.clear_syllable();
                    }
                    self.composer.push(p);
                }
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
                commit = self.finish();
            }
            Key::Backspace => {
                if !self.composer.is_empty() {
                    if !matches!(self.state, SyllableState::Rejected { tone: Some(_) }) {
                        self.composer.pop();
                    }
                    self.state = SyllableState::Composing;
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
        self.nodes().into_iter().map(|n| n.phrase).collect()
    }

    fn flush(&mut self) -> String {
        self.finish()
    }

    /// 退回的音節在 preedit 中的位置。
    fn dead_code(&self) -> Option<(usize, usize)> {
        let SyllableState::Rejected { .. } = self.state else {
            return None;
        };
        let len = self.pending_text().chars().count();
        Some((self.caret(&self.nodes()), len))
    }

    fn take_picks(&mut self) -> Vec<Pick> {
        std::mem::take(&mut self.picks)
    }

    fn set_preferred(&mut self, preferred: Arc<Preferred>) {
        self.preferred = preferred;
    }

    fn take_reselection(&mut self) -> Option<(String, String)> {
        self.reselected.take()
    }

    fn fix_slots(&self) -> Vec<FixSlot> {
        self.nodes_with_offsets()
            .into_iter()
            .filter(|(_, n)| !self.pins.contains(n))
            .filter_map(|(start, n)| {
                let alts: Vec<Alt> = self.node_alts(&n).into_iter().map(|(a, _)| a).collect();
                (!alts.is_empty()).then_some(FixSlot {
                    start,
                    text: n.phrase,
                    alts,
                })
            })
            .collect()
    }

    fn apply_fixes(&mut self, fixes: &[Fix]) -> EngineResponse {
        let mut pins = Vec::new();
        let mut olds: Vec<String> = Vec::new();
        for (start, n) in self.nodes_with_offsets() {
            if self.pins.contains(&n) {
                continue;
            }
            let Some(fix) = fixes
                .iter()
                .find(|f| f.start == start && f.from == n.phrase)
            else {
                continue;
            };
            if let Some((_, readings)) = self
                .node_alts(&n)
                .into_iter()
                .find(|(a, _)| a.text == fix.to)
            {
                olds.push(n.phrase.clone());
                pins.push((
                    Node {
                        phrase: fix.to.clone(),
                        ..n
                    },
                    readings,
                ));
            }
        }
        // 沒固定的詞不會和已固定的詞重疊，不用移除其他 pin；換讀音也不影響其他詞的位置（音節數不變）。
        for ((node, readings), old) in pins.into_iter().zip(olds) {
            let before = self
                .readings
                .splice(node.start..node.start + node.len, readings)
                .collect();
            self.fixed
                .retain(|(n, _, _)| !n.overlaps(node.start, node.start + node.len));
            self.fixed.push((node.clone(), old, before));
            self.pins.push(node);
        }
        self.response(String::new())
    }

    fn revert_fixes(&mut self, fixes: &[Fix]) -> EngineResponse {
        for (start, n) in self.nodes_with_offsets() {
            let Some(i) = self.fixed.iter().position(|(node, old, _)| {
                (node.start, node.len, &node.phrase) == (n.start, n.len, &n.phrase)
                    && fixes
                        .iter()
                        .any(|f| f.start == start && f.from == n.phrase && f.to == *old)
            }) else {
                continue;
            };
            let (node, old, readings) = self.fixed.remove(i);
            self.pins
                .retain(|p| !p.overlaps(node.start, node.start + node.len));
            self.readings
                .splice(node.start..node.start + node.len, readings);
            // 復原的詞也固定，不再列入修正（也不會再被自動改）。
            self.pins.push(Node {
                phrase: old,
                ..node
            });
        }
        self.response(String::new())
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
    fn unknown_syllable_is_kept_and_marked() {
        let mut e = engine();
        let r = type_keys(&mut e, "su3xk4");
        assert_eq!((r.preedit.as_str(), r.cursor), ("你ㄌㄜˋ", 4));
        assert_eq!(e.dead_code(), Some((1, 3)));
        assert_eq!(e.composed_text(), "你");
        // 直接打下一個字：留下的符號不會混進去。
        let r = type_keys(&mut e, "c");
        assert_eq!(r.preedit, "你ㄏ");
        assert_eq!(e.dead_code(), None);
        assert_eq!(type_keys(&mut e, "l3").preedit, "你好");
    }

    #[test]
    fn misspelled_syllable_is_corrected_when_unambiguous() {
        let dict = "ㄐㄩㄝˊ 決 -3.0\nㄐㄧㄝˊ 結 -3.0\n\
                    ㄅㄥ 崩 -3.0\nㄅㄥˊ 甭 -3.0\nㄅㄧㄥ 冰 -3.0\n";
        let mut e = BopomofoEngine::new(Dictionary::parse(dict));
        let r = type_keys(&mut e, "rmk6"); // ㄐㄩㄜˊ
        assert_eq!((r.preedit.as_str(), e.dead_code()), ("決", None));
        assert_eq!(e.readings, ["ㄐㄩㄝˊ"]);
        let r = type_keys(&mut e, "1j/ "); // ㄅㄨㄥ：ㄅㄥ 或 ㄅㄧㄥ
        assert_eq!(r.preedit, "決ㄅㄨㄥ");
        assert_eq!(e.dead_code(), Some((1, 3)));
        // 二聲只有 ㄅㄥˊ，但拼寫仍有兩種。
        assert_eq!(type_keys(&mut e, "6").preedit, "決ㄅㄨㄥˊ");
        assert_eq!(e.dead_code(), Some((1, 4)));
    }

    #[test]
    fn wrong_tone_keeps_spelling_and_can_be_retyped() {
        // ㄇㄧㄚ 可以糾正成 ㄇㄚ，但 ㄇㄧㄚˇ 查得到，所以只當成聲調打錯。
        let mut e = BopomofoEngine::new(Dictionary::parse("ㄇㄚ 媽 -3.0\nㄇㄧㄚˇ 乜 -3.0\n"));
        assert_eq!(type_keys(&mut e, "au8 ").preedit, "ㄇㄧㄚ");
        assert_eq!(e.dead_code(), Some((0, 3)));
        // 換聲調再試：仍不對就換成新的聲調，對了就完成。
        assert_eq!(type_keys(&mut e, "4").preedit, "ㄇㄧㄚˋ");
        assert_eq!(e.dead_code(), Some((0, 4)));
        assert_eq!(type_keys(&mut e, "3").preedit, "乜");
        assert_eq!(e.dead_code(), None);
    }

    /// 換聲調時也會糾正：唯一的拼寫 ㄇㄚ 沒有二聲，ㄇㄧㄚˊ 留紅字；換成一聲後改成 ㄇㄚ。
    #[test]
    fn retyped_tone_can_be_corrected() {
        let mut e = engine();
        assert_eq!(type_keys(&mut e, "au86").preedit, "ㄇㄧㄚˊ");
        let r = e.handle_key(Key::Space);
        assert_eq!((r.preedit.as_str(), e.dead_code()), ("媽", None));
    }

    #[test]
    fn backspace_edits_rejected_syllable() {
        let mut e = engine();
        type_keys(&mut e, "su3xk4");
        assert_eq!(e.handle_key(Key::Backspace).preedit, "你ㄌㄜ");
        assert_eq!(e.dead_code(), None, "恢復一般組字");
        // 一聲沒有符號，刪最後一個注音符號；接著打的接在後面。
        assert_eq!(e.handle_key(Key::Space).preedit, "你ㄌㄜ");
        assert_eq!(e.dead_code(), Some((1, 2)));
        assert_eq!(e.handle_key(Key::Backspace).preedit, "你ㄌ");
        assert_eq!(e.dead_code(), None);
        assert_eq!(type_keys(&mut e, "l").preedit, "你ㄌㄠ");
        // 只有一個符號時刪完就沒有了。
        e.handle_key(Key::Esc);
        type_keys(&mut e, "x ");
        assert_eq!(e.dead_code(), Some((0, 1)));
        assert_eq!(e.handle_key(Key::Backspace).preedit, "");
        assert!(!e.handle_key(Key::Backspace).consumed);
    }

    #[test]
    fn rejected_syllable_is_never_sent() {
        let rejected = || {
            let mut e = engine();
            type_keys(&mut e, "su3xk4");
            e
        };
        let mut e = rejected();
        let r = e.handle_key(Key::Enter);
        assert_eq!((r.commit.as_str(), r.preedit.as_str()), ("你", ""));
        assert_eq!(e.dead_code(), None);

        let mut e = rejected();
        assert_eq!(e.flush(), "你");
        assert_eq!(e.dead_code(), None);

        let mut e = rejected();
        let r = e.handle_key(Key::Esc);
        assert_eq!((r.commit.as_str(), r.preedit.as_str()), ("", ""));
        assert_eq!(e.dead_code(), None);

        let mut e = rejected();
        e.reset();
        assert_eq!(e.dead_code(), None);
        assert_eq!(type_keys(&mut e, "su3").preedit, "你");
    }

    /// 紅字在句中時標示插入點，其他鍵和打到一半的音節一樣不動它。
    #[test]
    fn rejected_syllable_in_the_middle_is_marked_at_cursor() {
        // 詞的字數和音節數不同時，以畫面上的字元位置為準。
        let dict = "ㄋㄧˇ 你 -3.0\nㄏㄠˇ 好 -3.0\nㄇㄚ 媽媽媽 -3.0\n";
        let mut e = BopomofoEngine::new(Dictionary::parse(dict));
        type_keys(&mut e, "a8 su3cl3");
        e.handle_key(Key::Left);
        let r = type_keys(&mut e, "xk4");
        assert_eq!((r.preedit.as_str(), r.cursor), ("媽媽媽你ㄌㄜˋ好", 7));
        assert_eq!(e.dead_code(), Some((4, 3)));
        for key in [Key::Left, Key::Right, Key::Down, Key::Up, Key::Char('A')] {
            let same = e.handle_key(key);
            assert_eq!(same, r, "{key:?}");
            assert_eq!(e.dead_code(), Some((4, 3)), "{key:?}");
        }
        assert!(!e.handle_key(Key::Tab).consumed);
        assert_eq!(e.dead_code(), Some((4, 3)));
        assert_eq!(type_keys(&mut e, "su3").preedit, "媽媽媽你你好");
    }

    /// 套用與復原錯字修正時紅字留在原處。
    #[test]
    fn fixes_keep_rejected_syllable() {
        let fix = |from: &str, to: &str| Fix {
            start: 0,
            from: from.into(),
            to: to.into(),
            source: super::super::FixSource::Local,
        };
        let mut e = engine();
        type_keys(&mut e, "su3cl3xk4");
        assert_eq!(e.apply_fixes(&[fix("你好", "妳好")]).preedit, "妳好ㄌㄜˋ");
        assert_eq!(e.dead_code(), Some((2, 3)));
        assert_eq!(e.revert_fixes(&[fix("妳好", "你好")]).preedit, "你好ㄌㄜˋ");
        assert_eq!(e.dead_code(), Some((2, 3)));
    }

    #[test]
    fn reselection_reports_sentence_before_and_after() {
        let mut e = engine();
        type_keys(&mut e, "su3");
        e.handle_key(Key::Left);
        e.handle_key(Key::Space);
        e.handle_key(Key::Char('1'));
        assert_eq!(e.take_reselection(), None, "選回同一個詞不算改選");
        e.handle_key(Key::Space);
        e.handle_key(Key::Char('2'));
        assert_eq!(e.take_reselection(), Some(("你".into(), "妳".into())));
        assert_eq!(e.take_reselection(), None, "取出後清空");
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

    const NEAR_FIXTURE: &str = "\
ㄒㄧㄤˇ 想 -3.0
ㄒㄧㄤ 相 -3.2
ㄒㄧㄣˋ 信 -3.0
ㄒㄧㄣ 心 -3.1
ㄒㄧㄤ-ㄒㄧㄣˋ 相信 -4.0
";

    #[test]
    fn near_homophones_change_one_syllable_and_replace_readings() {
        let mut e = BopomofoEngine::new(Dictionary::parse(NEAR_FIXTURE));
        // ㄒㄧㄤˇ ㄒㄧㄣˋ：沒有「想信」這個詞，組成「想」「信」兩個詞。
        type_keys(&mut e, "vu;3vup4");
        assert_eq!(e.composed_text(), "想信");
        let slots = e.fix_slots();
        let alts: Vec<(&str, AltKind)> = slots[0]
            .alts
            .iter()
            .map(|a| (a.text.as_str(), a.kind))
            .collect();
        assert_eq!(alts, [("相", AltKind::NearHomophone)]);
        let fix = Fix {
            start: 0,
            from: "想".into(),
            to: "相".into(),
            source: super::super::FixSource::Local,
        };
        assert_eq!(e.apply_fixes(&[fix]).preedit, "相信");
        // 讀音跟著換成 ㄒㄧㄤ，固定的是「相」。
        assert_eq!(e.readings[0], "ㄒㄧㄤ");
        assert!(e.fix_slots().iter().all(|s| s.start != 0));
        // 在後面多打一個字後復原：讀音換回 ㄒㄧㄤˇ，固定的是「想」。
        type_keys(&mut e, "vup4");
        let back = Fix {
            start: 0,
            from: "相".into(),
            to: "想".into(),
            source: super::super::FixSource::Local,
        };
        assert_eq!(
            e.revert_fixes(std::slice::from_ref(&back)).preedit,
            "想信信"
        );
        assert_eq!(e.readings[0], "ㄒㄧㄤˇ");
        assert!(e.fix_slots().iter().all(|s| s.start != 0));
        assert_eq!(e.revert_fixes(&[back]).preedit, "想信信", "只復原一次");
    }

    #[test]
    fn nasal_swaps_come_after_other_near_homophones() {
        let dict = "\
ㄧㄣ 因 -3.0
ㄧㄣˊ 銀 -4.0
ㄧㄥ 應 -3.2
ㄍㄞ 該 -3.0
ㄧㄥ-ㄍㄞ 應該 -3.1
";
        let mut e = BopomofoEngine::new(Dictionary::parse(dict));
        // ㄧㄣ ㄍㄞ：組成「因」「該」兩個詞。
        type_keys(&mut e, "up e9 ");
        assert_eq!(e.composed_text(), "因該");
        let near = |text: &str| Alt {
            text: text.into(),
            kind: AltKind::NearHomophone,
        };
        let alts = &e.fix_slots()[0].alts;
        assert_eq!(*alts, [near("銀"), near("應")]);
        let fix = Fix {
            start: 0,
            from: "因".into(),
            to: "應".into(),
            source: super::super::FixSource::Local,
        };
        assert_eq!(e.apply_fixes(&[fix]).preedit, "應該");
        assert_eq!(e.readings[0], "ㄧㄥ", "讀音一起換掉");
    }

    #[test]
    fn fix_slots_list_homophones_except_pinned() {
        let mut e = engine();
        type_keys(&mut e, "su3cl3a8 ");
        assert_eq!(e.composed_text(), "你好媽");
        let slots = e.fix_slots();
        // 「媽」沒有同音字，不列入。
        assert_eq!(slots.len(), 1);
        assert_eq!((slots[0].start, slots[0].text.as_str()), (0, "你好"));
        assert_eq!(slots[0].alts[0].text, "妳好");
        assert_eq!(slots[0].alts[0].kind, AltKind::Homophone);
        let fix = Fix {
            start: 0,
            from: "你好".into(),
            to: "妳好".into(),
            source: super::super::FixSource::Local,
        };
        let r = e.apply_fixes(&[fix]);
        assert_eq!(r.preedit, "妳好媽");
        assert!(r.commit.is_empty());
        assert!(e.fix_slots().is_empty(), "修正後固定，不再列入");
        // 固定住：之後組句仍保留。
        let r = type_keys(&mut e, "su3");
        assert_eq!(r.preedit, "妳好媽你");
        // 已固定的詞不修正。
        let fix = Fix {
            start: 0,
            from: "妳好".into(),
            to: "你好".into(),
            source: super::super::FixSource::Ai,
        };
        assert_eq!(e.apply_fixes(&[fix]).preedit, "妳好媽你");
    }

    // ---- 自動選字 ----

    const TA: &str = "\
ㄊㄚ 他 -2.0
ㄊㄚ 她 -3.0
ㄇㄣ˙ 們 -3.0
ㄊㄚ-ㄇㄣ˙ 他們 -4.0
";

    fn preferring(dict: &str, pairs: &[(&str, &str)]) -> BopomofoEngine {
        let mut e = BopomofoEngine::new(Dictionary::parse(dict));
        let pairs = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
        e.set_preferred(Arc::new(pairs.collect()));
        e
    }

    fn pick(key: &str, text: &str, default: &str, explicit: bool) -> Pick {
        Pick {
            key: key.into(),
            text: text.into(),
            default: default.into(),
            explicit,
        }
    }

    #[test]
    fn preferred_single_char_keeps_segmentation_and_order() {
        let mut e = preferring(TA, &[("ㄊㄚ", "她")]);
        assert_eq!(type_keys(&mut e, "w8 ").preedit, "她");
        // 沒有固定：原字仍在修正候選中。
        assert_eq!(e.fix_slots()[0].alts[0].text, "他");
        assert_eq!(e.handle_key(Key::Down).candidates, ["他", "她"]);
        assert_eq!(e.default_candidate(), 0);
        assert_eq!(e.handle_key(Key::Enter).preedit, "他", "Enter 仍選第一個");
        e.reset();
        assert_eq!(type_keys(&mut e, "w8 ap7").preedit, "他們");
    }

    /// 原本只當候選的「台泥」學會後組得出來；改回「尼」時算進「台泥」那一組，才換得回來。
    #[test]
    fn preferred_word_is_composed_and_can_change_back() {
        let dict = "ㄊㄞˊ 台 -3.0\nㄋㄧˊ 尼 -4.0\nㄋㄧˊ 泥 -4.5\n";
        let mut e = preferring(dict, &[]);
        e.dict.add_candidate_words(&crate::words::WordList::parse(
            "台泥\n",
            &crate::words::WordFilter::default(),
        ));
        assert_eq!(type_keys(&mut e, "w96su6").preedit, "台尼");
        e.handle_key(Key::Down);
        assert_eq!(e.handle_key(Key::Char('1')).preedit, "台泥");
        e.handle_key(Key::Enter);
        let word = "ㄊㄞˊ-ㄋㄧˊ";
        assert_eq!(e.take_picks(), [pick(word, "台泥", "台尼", true)]);

        e.set_preferred(Arc::new(Preferred::from([(word.into(), "台泥".into())])));
        assert_eq!(type_keys(&mut e, "w96su6").preedit, "台泥");
        assert_eq!(e.handle_key(Key::Down).candidates, ["台泥", "尼", "泥"]);
        assert_eq!(e.handle_key(Key::Char('2')).preedit, "台尼");
        assert_eq!(e.flush(), "台尼");
        assert_eq!(
            e.take_picks(),
            [
                pick("ㄊㄞˊ", "台", "台", false),
                pick(word, "台尼", "台尼", false),
                pick("ㄋㄧˊ", "尼", "尼", true),
            ]
        );
    }

    #[test]
    fn picks_follow_word_boundaries_and_skip_cancelled_text() {
        let mut e = preferring(TA, &[("ㄊㄚ", "她")]);
        type_keys(&mut e, "w8 ap7w8 w8");
        assert_eq!(e.flush(), "他們她", "未完成的符號丟掉");
        assert_eq!(
            e.take_picks(),
            [
                pick("ㄊㄚ-ㄇㄣ˙", "他們", "他們", false),
                pick("ㄊㄚ", "她", "他", false),
            ],
            "原預設不受學習影響"
        );
        type_keys(&mut e, "w8 ");
        e.handle_key(Key::Esc);
        assert!(e.take_picks().is_empty());
    }

    /// 錯字修正固定的、復原後固定的詞都不算明確選字。
    #[test]
    fn fixed_and_reverted_words_are_not_explicit() {
        let fix = |from: &str, to: &str| Fix {
            start: 0,
            from: from.into(),
            to: to.into(),
            source: super::super::FixSource::Local,
        };
        let mut e = preferring(TA, &[]);
        type_keys(&mut e, "w8 ");
        assert_eq!(e.apply_fixes(&[fix("他", "她")]).preedit, "她");
        e.flush();
        assert_eq!(e.take_picks(), [pick("ㄊㄚ", "她", "他", false)]);

        let mut e = preferring(TA, &[("ㄊㄚ", "她")]);
        type_keys(&mut e, "w8 ");
        e.apply_fixes(&[fix("她", "他")]);
        assert_eq!(e.revert_fixes(&[fix("他", "她")]).preedit, "她");
        e.flush();
        assert_eq!(e.take_picks(), [pick("ㄊㄚ", "她", "他", false)]);
    }
}
