//! 組字區錯字修正的本機規則（AI 判斷見 [`crate::ai::correction_prompt`]）。
//!
//! 引擎以 [`crate::engine::Engine::fix_slots`] 列出可修正的位置與候選（同音字、近音字；字根表另有
//! 同碼字），這裡比較換字前後那一段文字的常用程度，決定要不要修正：
//! - 詞語分數：注音詞庫中 1–4 字的詞與它的分數（log10 機率，取各讀音中最高的，
//!   [`PhraseSet::from_dictionary`]）；學習紀錄中被選取過或自己打過的內容裡的 2–4 字片段算
//!   [`LEARNED_SCORE`]（[`PhraseSet::add`]，見 [`crate::learn::LearnStore::phrases`]），兩者取高的。
//! - 一段文字的分數：把它切成 1–4 字的詞，取分數總和最高的切法；查不到的單字算 [`UNKNOWN_CHAR`]。
//! - 每個位置看它和前後各 [`WINDOW`] 個字：換成候選後分數比原本高出至少 [`MIN_GAIN`]
//!   （近音候選再多要 [`NEAR_EXTRA`]）才算數；有多個候選算數時取高出最多的，
//!   和第二名差不到 [`TIE_GAP`] 就不修正（避免亂改）。只看和原字（詞）字數相同的候選。
//! - 換字後，改到的字要落在最佳切法中 2 字以上的詞裡才算數。前後文組不成詞時分數只反映單字
//!   常用度：詞庫沒有「台泥」也沒有「台你」，「你」又比「泥」常用得多，不加這條就會標「泥→你」。
//! - 位置之間依序挑選：先取高出最多的修正套進句子，其他位置用改過的句子重新判斷。相鄰兩個位置常常
//!   在修同一個錯（「知到」改「知→直」或「到→道」都通順），這樣只會留下一個；因為它而不再夠格的
//!   修正中高出最多的，留作另一個選擇（[`Choice::alt`]）。只看詞語分數分不出該修哪個字
//!   （「你知到」是「到→道」、「知到世界的盡頭」是「知→直」），交給使用者選。
//! - 只看詞語分數判斷不了的錯字（例如「我再家裡」：「我再｜家裡」和「我｜在｜家裡」分數差不多）
//!   留給 AI 判斷；但使用者自己常修正的錯字（[`FixHabits`]，例如常把「在」打成「再」），在記過的
//!   情境中（換字處的前一字和後一字都和某次修正時相同）門檻放寬到 [`LEARNED_MIN_GAIN`]：換了不會明顯
//!   更不通順就提示，和其他候選接近時也不放棄。情境不同時照一般門檻：只看詞語分數，常用字（在、的）
//!   換進去分數常常反而變高，不看情境放寬會亂標（「再見了朋友」「做得很好」）；只看一邊也會亂標
//!   （學了「我再家→我在家」後每個「我再…」都標）。
//! - 自動改字（[`auto_fixes`]）：使用者定義的規則（[`AutoRule`]），以及可選的、情境吻合又套用夠多次的
//!   常修正錯字，不用按 Tab 就直接改。
//!
//! 每次組好的句子改變時在按鍵路徑上同步執行，只看組字區，查詢都是雜湊表。

use std::collections::HashMap;

use crate::engine::bopomofo::Dictionary;
use crate::engine::{AltKind, Fix, FixSlot, FixSource};

/// 詞語分數表收的詞語長度。
const MAX_WORD: usize = 4;
/// 學習紀錄片段的長度。
const MIN_LEARNED: usize = 2;
/// 學習紀錄片段的分數（約是常用詞的程度）。
pub const LEARNED_SCORE: f64 = -3.5;
/// 查不到的單字（標點、表外字）的分數。
pub const UNKNOWN_CHAR: f64 = -8.0;
/// 每個位置前後各看幾個字。
pub const WINDOW: usize = 3;
/// 換字後分數至少要高出多少才修正。
pub const MIN_GAIN: f64 = 1.0;
/// 近音候選（聲調不同、捲舌音互換）比同音、同碼候選多要的分數。
pub const NEAR_EXTRA: f64 = 0.5;
/// 第一名和第二名候選的差距不到這個值就不修正。
pub const TIE_GAP: f64 = 0.2;
/// 常修正的錯字（[`FixHabits`]）在記過的情境中（前一字與後一字都相同）放寬的門檻：
/// 換了之後不會明顯更不通順就提示（容許稍微變差）。
pub const LEARNED_MIN_GAIN: f64 = -0.5;

/// 兩個等長字詞只差一個字、而且兩邊都是漢字時，回傳那個字的位置與那一對字（原字, 新字）。
/// 常修正的錯字以字為單位記錄與比對：注音的修正與改選是詞或整句，從中取出改掉的那個字。
pub fn char_change(from: &str, to: &str) -> Option<(usize, char, char)> {
    let a: Vec<char> = from.chars().collect();
    let b: Vec<char> = to.chars().collect();
    if a.len() != b.len() {
        return None;
    }
    let mut diff = a.iter().zip(&b).enumerate().filter(|(_, (x, y))| x != y);
    let (i, (&x, &y)) = diff.next()?;
    if diff.next().is_some() {
        return None;
    }
    let han = |c: char| !c.is_ascii() && c.is_alphabetic();
    (han(x) && han(y)).then_some((i, x, y))
}

/// 同 [`char_change`]，只取那一對字。
pub fn char_pair(from: &str, to: &str) -> Option<(char, char)> {
    char_change(from, to).map(|(_, a, b)| (a, b))
}

/// 一個生效的常修正錯字：改成的字、記過的情境（改的時候的前一字、後一字），以及次數。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Habit {
    pub to: char,
    pub contexts: Vec<(Option<char>, Option<char>)>,
    pub accepted: u32,
    pub rejected: u32,
    /// 能否附給雲端 profile：只要有一次在不可用雲端的 App 中記錄就是 `false`。
    pub cloud_ok: bool,
}

/// 學到的常修正錯字要自動改（[`crate::config::Correction::auto_learned`]）時，至少要套用幾次、
/// 而且從沒被拒絕過。
pub const AUTO_MIN_ACCEPTS: u32 = 3;

/// 已生效的常修正錯字：原字 → 常被改成的字與情境（由學習紀錄依次數決定哪些生效）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FixHabits(HashMap<char, Vec<Habit>>);

impl FixHabits {
    /// 加入（或換掉同一對的）`from → habit.to`。
    pub fn insert(&mut self, from: char, habit: Habit) {
        let habits = self.0.entry(from).or_default();
        habits.retain(|h| h.to != habit.to);
        habits.push(habit);
    }

    fn habit(&self, from: char, to: char) -> Option<&Habit> {
        self.0.get(&from)?.iter().find(|h| h.to == to)
    }

    /// `from` 換成 `to` 是否正是一個生效的常修正錯字（只差一個字，見 [`char_change`]），不看情境。
    pub fn is_active(&self, from: &str, to: &str) -> bool {
        char_pair(from, to).is_some_and(|(a, b)| self.habit(a, b).is_some())
    }

    /// 生效的 `from → to`，而且換字處的前一字與後一字都和某次記過的情境相同（句首句尾以外至少一邊有字）。
    /// 只看一邊會亂標：學了「我再家→我在家」後，每個「我再…」都會被標。
    pub fn fits(&self, from: char, to: char, before: Option<char>, after: Option<char>) -> bool {
        (before.is_some() || after.is_some())
            && self
                .habit(from, to)
                .is_some_and(|h| h.contexts.contains(&(before, after)))
    }

    /// 情境吻合（見 [`FixHabits::fits`]）、套用至少 [`AUTO_MIN_ACCEPTS`] 次且沒被拒絕過：可以自動改。
    pub fn auto_ok(&self, from: char, to: char, before: Option<char>, after: Option<char>) -> bool {
        self.fits(from, to, before, after)
            && self
                .habit(from, to)
                .is_some_and(|h| h.accepted >= AUTO_MIN_ACCEPTS && h.rejected == 0)
    }

    /// `from` 常被改成的字。
    pub fn targets(&self, from: char) -> Vec<char> {
        self.0
            .get(&from)
            .map_or_else(Vec::new, |hs| hs.iter().map(|h| h.to).collect())
    }

    /// 全部生效的字對與情境（AI 判斷時當作使用者的習慣），依原字排序。
    pub fn all(&self) -> Vec<(char, &Habit)> {
        let mut out: Vec<(char, &Habit)> = self
            .0
            .iter()
            .flat_map(|(&from, hs)| hs.iter().map(move |h| (from, h)))
            .collect();
        out.sort_by_key(|(from, h)| (*from, h.to));
        out
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// 使用者自己定義的自動改字規則：組字區出現 `from` 這一段就換成 `to`（等長，見 [`AutoRule::parse`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct AutoRule {
    pub from: Vec<char>,
    pub to: Vec<char>,
}

impl AutoRule {
    /// 一行「錯的→對的」（也接受 `->`、`=>`），前後空白忽略。兩邊字數要一樣而且不同：
    /// 組字區只能逐字換成候選，不能增刪字。
    pub fn parse(line: &str) -> Result<Self, String> {
        let (from, to) = ["→", "->", "=>"]
            .iter()
            .find_map(|sep| line.split_once(sep))
            .ok_or_else(|| format!("「{line}」：要寫成「錯的→對的」"))?;
        let (from, to) = (from.trim(), to.trim());
        let (a, b): (Vec<char>, Vec<char>) = (from.chars().collect(), to.chars().collect());
        if a.is_empty() || a.len() != b.len() {
            return Err(format!("「{line}」：兩邊字數要一樣"));
        }
        if a == b {
            return Err(format!("「{line}」：兩邊相同"));
        }
        Ok(Self { from: a, to: b })
    }

    /// 改掉的每一對字（只列不同的位置）。
    pub fn pairs(&self) -> impl Iterator<Item = (char, char)> + '_ {
        self.from
            .iter()
            .zip(&self.to)
            .filter(|(a, b)| a != b)
            .map(|(&a, &b)| (a, b))
    }
}

/// 解析設定中的規則，略過空行與格式不對的（設定視窗另外用 [`AutoRule::parse`] 顯示錯誤）。
pub fn parse_auto_rules(lines: &[String]) -> Vec<AutoRule> {
    lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| AutoRule::parse(l).ok())
        .collect()
}

/// 要自動改的字：使用者定義的規則，以及（`learned` 時）情境吻合、套用夠多次的常修正錯字
/// （[`FixHabits::auto_ok`]）。每個改法都要能用該位置的候選做到（字根表可以換成表中有碼的字；
/// 注音只能換成同音、近音詞），做不到的整條規則略過。依位置排序，不重疊。
pub fn auto_fixes(
    composed: &str,
    slots: &[FixSlot],
    rules: &[AutoRule],
    habits: &FixHabits,
    learned: bool,
) -> Vec<Fix> {
    let chars: Vec<char> = composed.chars().collect();
    let len = |s: &FixSlot| s.text.chars().count();
    let slot_at = |q: usize| slots.iter().find(|s| s.start <= q && q < s.start + len(s));
    let mut out: Vec<Fix> = Vec::new();
    for rule in rules {
        let n = rule.from.len();
        let mut p = 0;
        while p + n <= chars.len() {
            if chars[p..p + n] != rule.from[..] {
                p += 1;
                continue;
            }
            let mut fixes: Vec<Fix> = Vec::new();
            let mut ok = true;
            for k in (0..n).filter(|&k| rule.from[k] != rule.to[k]) {
                let Some(slot) = slot_at(p + k) else {
                    ok = false;
                    break;
                };
                if fixes.iter().any(|f| f.start == slot.start) {
                    continue;
                }
                // 位置上的字詞中落在規則範圍內的字換成規則的字，其他不動。
                let target: String = slot
                    .text
                    .chars()
                    .enumerate()
                    .map(|(j, c)| {
                        let at = slot.start + j;
                        if (p..p + n).contains(&at) {
                            rule.to[at - p]
                        } else {
                            c
                        }
                    })
                    .collect();
                if !slot.alts.iter().any(|a| a.text == target) {
                    ok = false;
                    break;
                }
                fixes.push(Fix {
                    start: slot.start,
                    from: slot.text.clone(),
                    to: target,
                    source: FixSource::Local,
                });
            }
            if ok && !fixes.iter().any(|f| out.iter().any(|o| o.start == f.start)) {
                out.extend(fixes);
                p += n;
            } else {
                p += 1;
            }
        }
    }
    if learned {
        for slot in slots {
            if out.iter().any(|o| o.start == slot.start) {
                continue;
            }
            let found = slot.alts.iter().find(|alt| {
                char_change(&slot.text, &alt.text).is_some_and(|(i, a, b)| {
                    let at = slot.start + i;
                    let before = at.checked_sub(1).map(|j| chars[j]);
                    habits.auto_ok(a, b, before, chars.get(at + 1).copied())
                })
            });
            if let Some(alt) = found {
                out.push(Fix {
                    start: slot.start,
                    from: slot.text.clone(),
                    to: alt.text.clone(),
                    source: FixSource::Local,
                });
            }
        }
    }
    out.sort_by_key(|f| f.start);
    out
}

/// 詞語與分數（log10 機率）。
#[derive(Debug, Default)]
pub struct PhraseSet(HashMap<String, f64>);

impl PhraseSet {
    /// 注音詞庫中 1–4 字的詞，分數取各讀音中最高的。
    pub fn from_dictionary(dict: &Dictionary) -> Self {
        let mut map: HashMap<String, f64> = HashMap::new();
        for (word, score) in dict.scored_words() {
            if word.chars().count() > MAX_WORD {
                continue;
            }
            map.entry(word.to_string())
                .and_modify(|s| *s = s.max(score))
                .or_insert(score);
        }
        Self(map)
    }

    /// 加入 `text` 中所有 2–4 字的片段（學習紀錄用），分數是 [`LEARNED_SCORE`]。
    pub fn add(&mut self, text: &str) {
        let chars: Vec<char> = text.chars().collect();
        for len in MIN_LEARNED..=MAX_WORD {
            for w in chars.windows(len) {
                self.0.insert(w.iter().collect(), LEARNED_SCORE);
            }
        }
    }

    pub fn contains(&self, word: &str) -> bool {
        self.0.contains_key(word)
    }

    fn score(&self, word: &str) -> Option<f64> {
        self.0.get(word).copied()
    }
}

/// 一個要標示的修正，以及和它衝突的另一個選擇（修同一個錯的另一種改法，可能在另一個位置）。
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub fix: Fix,
    pub alt: Option<Fix>,
}

impl Choice {
    pub fn new(fix: Fix) -> Self {
        Self { fix, alt: None }
    }

    /// 修正或另一個選擇是否動到第 `start` 個字起的位置。
    pub fn touches(&self, start: usize) -> bool {
        self.fix.start == start || self.alt.as_ref().is_some_and(|a| a.start == start)
    }
}

/// 依模組說明的規則，找出組好句子 `composed` 中要修正的位置，依位置排序。
pub fn local_fixes(
    composed: &str,
    slots: &[FixSlot],
    phrases: &PhraseSet,
    learned: &PhraseSet,
    habits: &FixHabits,
) -> Vec<Choice> {
    let mut chars: Vec<char> = composed.chars().collect();
    let score = |w: &str| match (phrases.score(w), learned.score(w)) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let mut open: Vec<&FixSlot> = slots
        .iter()
        .filter(|s| s.start + s.text.chars().count() <= chars.len())
        .collect();
    let fix = |slot: &FixSlot, to: &str| Fix {
        start: slot.start,
        from: slot.text.clone(),
        to: to.to_string(),
        source: FixSource::Local,
    };
    let mut out: Vec<Choice> = Vec::new();
    // 依序挑選：每輪取高出最多的位置套進句子，其他位置用改過的句子重新判斷。
    loop {
        let ranked: Vec<(usize, f64, &str)> = open
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                best_alt(&chars, slot, &score, habits).map(|(g, to)| (i, g, to))
            })
            .collect();
        let Some(&(i, _, to)) = ranked.iter().max_by(|a, b| a.1.total_cmp(&b.1)) else {
            break;
        };
        let chosen = fix(open[i], to);
        let len = chosen.to.chars().count();
        chars.splice(chosen.start..chosen.start + len, chosen.to.chars());
        // 套用後不再夠格的修正：高出最多的留作另一個選擇，這些位置不再考慮。
        let displaced: Vec<(usize, f64, &str)> = ranked
            .iter()
            .copied()
            .filter(|&(j, _, _)| j != i && best_alt(&chars, open[j], &score, habits).is_none())
            .collect();
        let alt = displaced
            .iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|&(j, _, to)| fix(open[j], to));
        let mut drop: Vec<usize> = displaced.iter().map(|&(j, _, _)| j).collect();
        drop.push(i);
        drop.sort_unstable();
        for j in drop.into_iter().rev() {
            open.remove(j);
        }
        out.push(Choice { fix: chosen, alt });
    }
    out.sort_by_key(|c| c.fix.start);
    out
}

/// 位置 `slot` 在句子 `chars` 中最好的候選與高出的分數；沒有夠格的候選或平手時回傳 `None`。
/// 只考慮和原字（詞）字數相同的候選，套用後其他位置不用位移。
fn best_alt<'a>(
    chars: &[char],
    slot: &'a FixSlot,
    score: &impl Fn(&str) -> Option<f64>,
    habits: &FixHabits,
) -> Option<(f64, &'a str)> {
    let len = slot.text.chars().count();
    let end = slot.start + len;
    let left = &chars[slot.start.saturating_sub(WINDOW)..slot.start];
    let right = &chars[end..(end + WINDOW).min(chars.len())];
    let window = |mid: &str| -> Vec<char> {
        left.iter()
            .copied()
            .chain(mid.chars())
            .chain(right.iter().copied())
            .collect()
    };
    let (base, _) = best_segmentation(&window(&slot.text), score);
    // (超過門檻多少, 候選, 是否為常修正的錯字)
    let mut margins: Vec<(f64, &str, bool)> = slot
        .alts
        .iter()
        .filter(|alt| alt.text.chars().count() == len)
        .filter_map(|alt| {
            let (alt_score, word_len) = best_segmentation(&window(&alt.text), score);
            let gain = alt_score - base;
            // 改到的字都要落在 2 字以上的詞裡：否則只是在比單字常用度（「台泥」會被改成「台你」）。
            let in_words = slot
                .text
                .chars()
                .zip(alt.text.chars())
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .all(|(i, _)| word_len[left.len() + i] >= 2);
            // 常修正的錯字在記過的情境中才放寬：看換字處的前一字、後一字（可能在詞內或詞外）。
            let habit = char_change(&slot.text, &alt.text).is_some_and(|(i, a, b)| {
                let at = slot.start + i;
                let before = at.checked_sub(1).map(|j| chars[j]);
                let after = chars.get(at + 1).copied();
                habits.fits(a, b, before, after)
            });
            let need = if habit {
                LEARNED_MIN_GAIN
            } else if alt.kind == AltKind::NearHomophone {
                MIN_GAIN + NEAR_EXTRA
            } else {
                MIN_GAIN
            };
            // 常修正的錯字是使用者自己的習慣，不受「要組成詞」限制。
            (gain >= need && (habit || in_words)).then_some((gain - need, alt.text.as_str(), habit))
        })
        .collect();
    margins.sort_by(|a, b| b.0.total_cmp(&a.0));
    let best = *margins.first()?;
    // 常修正的錯字是使用者自己的習慣，和其他候選分數接近時也照樣提示。
    if !best.2
        && margins
            .get(1)
            .is_some_and(|(second, _, _)| best.0 - second < TIE_GAP)
    {
        return None;
    }
    Some((best.0, best.1))
}

/// 把 `chars` 切成 1–4 字的詞，回傳分數總和最高的切法的分數，以及每個字在這個切法中所在詞的長度；
/// 查不到的單字算 [`UNKNOWN_CHAR`]。
pub(crate) fn best_segmentation(
    chars: &[char],
    score: &impl Fn(&str) -> Option<f64>,
) -> (f64, Vec<usize>) {
    let n = chars.len();
    let mut best = vec![f64::NEG_INFINITY; n + 1];
    // 到第 end 個字為止的最佳切法中，最後一個詞的長度。
    let mut last = vec![0usize; n + 1];
    best[0] = 0.0;
    for end in 1..=n {
        for len in 1..=MAX_WORD.min(end) {
            let start = end - len;
            let word: String = chars[start..end].iter().collect();
            let s = match score(&word) {
                Some(s) => s,
                None if len == 1 => UNKNOWN_CHAR,
                None => continue,
            };
            if best[start] + s > best[end] {
                best[end] = best[start] + s;
                last[end] = len;
            }
        }
    }
    let mut word_len = vec![1; n];
    let mut end = n;
    while end > 0 {
        let len = last[end];
        word_len[end - len..end].fill(len);
        end -= len;
    }
    (best[n], word_len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Alt;

    /// 用詞庫格式建詞語分數表（讀音隨便填，只看詞與分數）。
    fn scored(words: &[(&str, f64)]) -> PhraseSet {
        let text: String = words.iter().map(|(w, s)| format!("ㄅ {w} {s}\n")).collect();
        PhraseSet::from_dictionary(&Dictionary::parse(&text))
    }

    fn slot(start: usize, text: &str, alts: &[(&str, AltKind)]) -> FixSlot {
        FixSlot {
            start,
            text: text.into(),
            alts: alts
                .iter()
                .map(|&(t, kind)| Alt {
                    text: t.into(),
                    kind,
                })
                .collect(),
        }
    }

    fn fixes(composed: &str, slots: &[FixSlot], phrases: &PhraseSet) -> Vec<(usize, String)> {
        local_fixes(
            composed,
            slots,
            phrases,
            &PhraseSet::default(),
            &FixHabits::default(),
        )
        .into_iter()
        .map(|c| (c.fix.start, c.fix.to))
        .collect()
    }

    const SAME: AltKind = AltKind::SameCode;
    const SOUND: AltKind = AltKind::Homophone;
    const NEAR: AltKind = AltKind::NearHomophone;

    /// 實際詞庫的分數：「先想」也是詞，但「先｜相信」比「先想｜信」常用得多。
    fn xiang() -> PhraseSet {
        scored(&[
            ("先", -3.41),
            ("想", -3.17),
            ("相", -3.25),
            ("信", -3.52),
            ("先想", -5.85),
            ("相信", -3.87),
        ])
    }

    #[test]
    fn fixes_when_candidate_makes_text_much_more_common() {
        let slots = [slot(1, "想", &[("相", NEAR)])];
        assert_eq!(fixes("先想信", &slots, &xiang()), [(1, "相".to_string())]);
    }

    #[test]
    fn fix_must_form_a_word() {
        // 實際詞庫的分數：「台泥」「台你」都不是詞，「你」只是比「泥」常用，不修正。
        let words = [("台", -2.87), ("泥", -4.55), ("你", -2.97)];
        let slots = [slot(1, "泥", &[("你", NEAR)])];
        assert!(fixes("台泥", &slots, &scored(&words)).is_empty());
        let mut with_word = words.to_vec();
        with_word.push(("台你", -4.0));
        assert_eq!(
            fixes("台泥", &slots, &scored(&with_word)),
            [(1, "你".to_string())]
        );
    }

    #[test]
    fn small_gain_is_not_fixed() {
        // 「我再｜家裡」和「我｜在｜家裡」分數差不多：不修正，留給 AI。
        let p = scored(&[
            ("我", -2.47),
            ("再", -3.34),
            ("在", -2.43),
            ("家裡", -4.39),
            ("我再", -4.88),
        ]);
        let slots = [slot(1, "再", &[("在", SOUND)])];
        assert!(fixes("我再家裡", &slots, &p).is_empty());
    }

    #[test]
    fn near_candidates_need_more_gain() {
        // 高出 1.2：同音候選算數，近音候選不算。
        let p = scored(&[("甲", -3.0), ("乙", -3.0), ("丙", -3.0), ("甲丙", -4.8)]);
        assert_eq!(
            fixes("甲乙", &[slot(1, "乙", &[("丙", SOUND)])], &p),
            [(1, "丙".to_string())]
        );
        assert!(fixes("甲乙", &[slot(1, "乙", &[("丙", NEAR)])], &p).is_empty());
    }

    #[test]
    fn picks_largest_gain_and_skips_ties() {
        let p = scored(&[
            ("日", -3.0),
            ("木", -3.0),
            ("火", -3.0),
            ("東", -3.0),
            ("日火", -3.5),
            ("日東", -4.0),
        ]);
        let slots = [slot(1, "木", &[("東", SAME), ("火", SAME)])];
        assert_eq!(fixes("日木", &slots, &p), [(1, "火".to_string())]);
        let p = scored(&[("日", -3.0), ("木", -3.0), ("日火", -3.5), ("日東", -3.5)]);
        assert!(fixes("日木", &slots, &p).is_empty(), "平手不修正");
    }

    #[test]
    fn overlapping_fixes_keep_the_best_and_offer_the_other() {
        // 實際詞庫的分數：「你｜直到」和「你｜知道」都比「你｜知｜到」通順：標示高出最多的「到→道」，
        // 「知→直」留作另一個選擇（「知到世界的盡頭」要的是它）。
        let p = scored(&[
            ("你", -2.97),
            ("知", -3.32),
            ("到", -2.72),
            ("直", -3.54),
            ("道", -3.22),
            ("直到", -4.16),
            ("知道", -3.19),
        ]);
        let slots = [
            slot(1, "知", &[("直", NEAR)]),
            slot(2, "到", &[("道", SOUND)]),
        ];
        let got = local_fixes(
            "你知到",
            &slots,
            &p,
            &PhraseSet::default(),
            &FixHabits::default(),
        );
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].fix.start, got[0].fix.to.as_str()), (2, "道"));
        let alt = got[0].alt.as_ref().unwrap();
        assert_eq!(
            (alt.start, alt.from.as_str(), alt.to.as_str()),
            (1, "知", "直")
        );
    }

    #[test]
    fn independent_fixes_are_all_kept_in_order() {
        let p = xiang();
        let slots = [
            slot(5, "想", &[("相", NEAR)]),
            slot(1, "想", &[("相", NEAR)]),
        ];
        let got = local_fixes(
            "先想信。先想信",
            &slots,
            &p,
            &PhraseSet::default(),
            &FixHabits::default(),
        );
        let starts: Vec<usize> = got.iter().map(|c| c.fix.start).collect();
        assert_eq!(starts, [1, 5]);
        assert!(
            got.iter().all(|c| c.alt.is_none()),
            "互不衝突就沒有另一個選擇"
        );
    }

    #[test]
    fn only_window_around_slot_counts() {
        // 遠在 WINDOW 之外的字不影響判斷。
        let slots = [slot(7, "想", &[("相", NEAR)])];
        assert_eq!(
            fixes("一二三四五六先想信", &slots, &xiang()),
            [(7, "相".to_string())]
        );
    }

    #[test]
    fn learned_texts_count_as_known_words() {
        let mut learned = PhraseSet::default();
        learned.add("今天日火很好");
        assert!(learned.contains("日火很") && !learned.contains("今天日火很"));
        let p = scored(&[("日", -3.0), ("木", -3.0), ("火", -3.0)]);
        let got = local_fixes(
            "日木",
            &[slot(1, "木", &[("火", NEAR)])],
            &p,
            &learned,
            &FixHabits::default(),
        );
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].fix.source, FixSource::Local);
        // 位置超出句子（不該發生）時略過。
        let slots = [slot(5, "木", &[("火", NEAR)])];
        assert!(local_fixes("日木", &slots, &p, &learned, &FixHabits::default()).is_empty());
    }

    #[test]
    fn char_pair_needs_one_changed_han_char() {
        assert_eq!(char_pair("再", "在"), Some(('再', '在')));
        assert_eq!(char_pair("想信", "相信"), Some(('想', '相')));
        assert_eq!(char_pair("想信", "相心"), None, "改了兩個字");
        assert_eq!(char_pair("再", "再"), None, "沒改");
        assert_eq!(char_pair("再", "在家"), None, "字數不同");
        assert_eq!(char_pair("a", "b"), None, "不是漢字");
        assert_eq!(char_pair("，", "。"), None, "標點不算");
        assert_eq!(char_change("我再家", "我在家"), Some((1, '再', '在')));
    }

    /// (原字, 改成的字, 前一字, 後一字)，套用 2 次。
    fn habits(pairs: &[(char, char, Option<char>, Option<char>)]) -> FixHabits {
        counted(pairs, 2, 0)
    }

    fn counted(
        pairs: &[(char, char, Option<char>, Option<char>)],
        accepted: u32,
        rejected: u32,
    ) -> FixHabits {
        let mut h = FixHabits::default();
        for &(a, b, before, after) in pairs {
            h.insert(
                a,
                Habit {
                    to: b,
                    contexts: vec![(before, after)],
                    accepted,
                    rejected,
                    cloud_ok: true,
                },
            );
        }
        h
    }

    #[test]
    fn habits_relax_the_threshold() {
        // 換成「在」稍微差一點（像「我再家裡」）：一般不修正，常修正的錯字照樣提示。
        let p = scored(&[("我", -3.0), ("再", -3.0), ("在", -3.1), ("家", -3.0)]);
        let slots = [slot(1, "再", &[("在", SOUND)])];
        assert!(fixes("我再家", &slots, &p).is_empty());
        let got = local_fixes(
            "我再家",
            &slots,
            &p,
            &PhraseSet::default(),
            &habits(&[('再', '在', Some('我'), Some('家'))]),
        );
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].fix.to, "在");
        // 方向要對：學到的是「在→再」時不放寬。
        let got = local_fixes(
            "我再家",
            &slots,
            &p,
            &PhraseSet::default(),
            &habits(&[('在', '再', Some('我'), Some('家'))]),
        );
        assert!(got.is_empty());
    }

    #[test]
    fn habits_need_a_matching_neighbor() {
        let p = scored(&[
            ("我", -3.0),
            ("再", -3.0),
            ("在", -3.1),
            ("家", -3.0),
            ("他", -3.0),
        ]);
        let slots = [slot(1, "再", &[("在", SOUND)])];
        let learned = |before, after| habits(&[('再', '在', before, after)]);
        let got = |h: &FixHabits, text: &str| {
            local_fixes(text, &slots, &p, &PhraseSet::default(), h).len()
        };
        assert_eq!(
            got(&learned(Some('他'), Some('說')), "我再家"),
            0,
            "情境不同照一般門檻"
        );
        assert_eq!(
            got(&learned(Some('我'), Some('說')), "我再家"),
            0,
            "只有前一字相同不算"
        );
        assert_eq!(
            got(&learned(Some('他'), Some('家')), "我再家"),
            0,
            "只有後一字相同不算"
        );
        assert_eq!(
            got(&learned(Some('我'), Some('家')), "我再家"),
            1,
            "前後字都相同"
        );
        assert_eq!(
            got(&learned(None, None), "我再家"),
            0,
            "沒有情境（句首句尾）不算"
        );
    }

    #[test]
    fn habits_do_not_fix_what_reads_clearly_worse() {
        // 「再說」是詞：換成「在」明顯更不通順，即使在記過的情境中常修正也不提示。
        let p = scored(&[("再說", -3.0), ("再", -3.0), ("在", -3.0), ("說", -3.0)]);
        let slots = [slot(0, "再", &[("在", SOUND)])];
        let got = local_fixes(
            "再說",
            &slots,
            &p,
            &PhraseSet::default(),
            &habits(&[('再', '在', None, Some('說'))]),
        );
        assert!(got.is_empty());
    }

    #[test]
    fn habits_win_ties_and_match_one_char_inside_words() {
        // 兩個候選一樣好：一般平手不修正；其中一個是常修正的錯字時就提示它。
        let p = scored(&[("日", -3.0), ("木", -5.0), ("火", -3.0), ("東", -3.0)]);
        let slots = [slot(1, "木", &[("火", SOUND), ("東", SOUND)])];
        assert!(fixes("日木", &slots, &p).is_empty());
        let got = local_fixes(
            "日木",
            &slots,
            &p,
            &PhraseSet::default(),
            &habits(&[('木', '東', Some('日'), None)]),
        );
        assert_eq!(got[0].fix.to, "東");
        // 注音的位置是詞：詞裡只差一個字、而且那對字是常修正的錯字才算。
        let p = scored(&[("想信", -5.0), ("相信", -5.1)]);
        let slots = [slot(0, "想信", &[("相信", NEAR)])];
        assert!(fixes("想信", &slots, &p).is_empty());
        let got = local_fixes(
            "想信",
            &slots,
            &p,
            &PhraseSet::default(),
            &habits(&[('想', '相', None, Some('信'))]),
        );
        assert_eq!(got[0].fix.to, "相信");
    }

    #[test]
    fn auto_rule_parsing() {
        let r = AutoRule::parse(" 我再家 → 我在家 ").unwrap();
        assert_eq!(r.pairs().collect::<Vec<_>>(), [('再', '在')]);
        assert!(AutoRule::parse("再->在").is_ok() && AutoRule::parse("再=>在").is_ok());
        assert!(AutoRule::parse("再在").is_err(), "沒有箭頭");
        assert!(AutoRule::parse("再→在家").is_err(), "字數不同");
        assert!(AutoRule::parse("再→再").is_err(), "兩邊相同");
        assert!(AutoRule::parse("→").is_err(), "空的");
        let lines = ["再→在".to_string(), "".into(), "壞掉".into()];
        assert_eq!(parse_auto_rules(&lines).len(), 1);
    }

    #[test]
    fn auto_fixes_apply_rules_through_slot_candidates() {
        let rules = parse_auto_rules(&["我再家→我在家".into(), "的→得".into()]);
        let slots = [
            slot(1, "再", &[("在", SOUND)]),
            slot(3, "的", &[("地", SOUND)]), // 候選裡沒有「得」：做不到就略過
        ];
        let got = auto_fixes("我再家的", &slots, &rules, &FixHabits::default(), false);
        let got: Vec<(usize, &str)> = got.iter().map(|f| (f.start, f.to.as_str())).collect();
        assert_eq!(got, [(1, "在")]);
        // 規則的前後字不吻合就不改。
        assert!(auto_fixes("他再家", &slots, &rules, &FixHabits::default(), false).is_empty());
        // 注音的位置是詞：詞裡落在規則範圍內的字換掉，其他不動。
        let rules = parse_auto_rules(&["想信→相信".into()]);
        let slots = [slot(0, "想信", &[("相信", NEAR)])];
        let got = auto_fixes("想信你", &slots, &rules, &FixHabits::default(), false);
        assert_eq!(got[0].to, "相信");
    }

    #[test]
    fn auto_fixes_from_habits_need_option_context_and_clean_record() {
        let slots = [slot(1, "再", &[("在", SOUND)])];
        let ctx = [('再', '在', Some('我'), Some('家'))];
        let none: [AutoRule; 0] = [];
        let count =
            |h: &FixHabits, text: &str, on: bool| auto_fixes(text, &slots, &none, h, on).len();
        assert_eq!(count(&counted(&ctx, 3, 0), "我再家", false), 0, "沒開啟");
        assert_eq!(count(&counted(&ctx, 3, 0), "我再家", true), 1);
        assert_eq!(count(&counted(&ctx, 3, 0), "他再家", true), 0, "情境不同");
        assert_eq!(count(&counted(&ctx, 2, 0), "我再家", true), 0, "次數不夠");
        assert_eq!(count(&counted(&ctx, 5, 1), "我再家", true), 0, "被拒絕過");
    }

    #[test]
    fn phrase_set_keeps_one_to_four_chars_with_best_score() {
        let d = Dictionary::parse(
            "ㄋㄧˇ 你 -3\nㄋㄧ 你 -6\nㄋㄧˇ-ㄏㄠˇ 你好 -5\nㄚ-ㄚ-ㄚ-ㄚ-ㄚ 啊啊啊啊啊 -9\n",
        );
        let p = PhraseSet::from_dictionary(&d);
        assert_eq!(p.score("你"), Some(-3.0));
        assert!(p.contains("你好"));
        assert!(!p.contains("啊啊啊啊啊"));
    }
}
