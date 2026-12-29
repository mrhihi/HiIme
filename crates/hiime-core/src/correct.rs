//! 組字區錯字修正的本機規則（AI 判斷見 [`crate::ai::correction_prompt`]）。
//!
//! 引擎以 [`crate::engine::Engine::fix_slots`] 列出可修正的位置與候選（同音字、近音字；字根表另有
//! 同碼字與差一個字根的字），這裡比較換字前後那一段文字的常用程度，決定要不要修正：
//! - 詞語分數：注音詞庫中 1–4 字的詞與它的分數（log10 機率，取各讀音中最高的，
//!   [`PhraseSet::from_dictionary`]）；學習紀錄中被選取過或自己打過的內容裡的 2–4 字片段算
//!   [`LEARNED_SCORE`]（[`PhraseSet::add`]，見 [`crate::learn::LearnStore::phrases`]），兩者取高的。
//! - 一段文字的分數：把它切成 1–4 字的詞，取分數總和最高的切法；查不到的單字算 [`UNKNOWN_CHAR`]。
//! - 每個位置看它和前後各 [`WINDOW`] 個字：換成候選後分數比原本高出至少 [`MIN_GAIN`]
//!   （近音候選再多要 [`NEAR_EXTRA`]）才算數；有多個候選算數時取高出最多的，
//!   和第二名差不到 [`TIE_GAP`] 就不修正（避免亂改）。只看和原字（詞）字數相同的候選。
//! - 換字後，改到的字要落在最佳切法中 2 字以上的詞裡才算數。前後文組不成詞時分數只反映單字
//!   常用度：詞庫沒有「台泥」也沒有「台你」，「你」又比「泥」常用得多，不加這條就會標「泥→你」。
//! - 差一個字根的候選（[`AltKind::NearCode`]）很多又和讀音無關，條件較嚴：原字在原本的切法中要是單獨
//!   一個字（沒和鄰字組成詞），分數高出至少 [`DICT_MIN_GAIN`]。原句與換字後的分數都只看詞庫，不看
//!   學習紀錄：打過的文字記一次就算認識的詞，漏改送出過的錯字會變得不再標示。符合常修正的詞組時不受
//!   這些限制，和其他候選一樣計分（詞庫沒有的詞學會了也要能標）。它和其他候選（或彼此）
//!   分不出高下時，退回只比其他候選，不會讓原本會標的修正消失。
//! - 同音、近音、同碼的候選會看學習紀錄，使用者常打而詞庫沒有的詞才不會一直被標；但漏改送出過的錯字
//!   （「因該」）也因此變成認識的詞。所以學習紀錄讓原句分數變高、這些候選都不夠格時，再用差一個字根的
//!   條件只看詞庫判斷一次：很確定是錯字就仍要標。真的常打的詞若因此被標，加進詞語檔，或反方向的
//!   常修正詞組（「應該→因該」）生效後就不再標。這時它們和差一個字根的候選一起比，所以後者可能被取代，
//!   或因平手而不標，和沒有學習紀錄時一樣；原本就夠格的同音、近音、同碼候選不受影響。
//! - 位置之間依序挑選：先取高出最多的修正套進句子，其他位置用改過的句子重新判斷。相鄰兩個位置常常
//!   在修同一個錯（「知到」改「知→直」或「到→道」都通順），這樣只會留下一個；因為它而不再夠格的
//!   修正中高出最多的，留作另一個選擇（[`Choice::alt`]）。只看詞語分數分不出該修哪個字
//!   （「你知到」是「到→道」、「知到世界的盡頭」是「知→直」），交給使用者選。
//! - 只看詞語分數判斷不了的錯字（例如「我再家裡」：「我再｜家裡」和「我｜在｜家裡」分數差不多）
//!   留給 AI 判斷；但使用者自己常修正的錯字（[`FixHabits`]，記成詞組，例如「再家→在家」），句子中出現
//!   那個詞組時門檻放寬到 [`LEARNED_MIN_GAIN`]：換了不會明顯更不通順就提示，和其他候選接近時也不放棄。
//!   其他地方照一般門檻：只看詞語分數，常用字（在、的）換進去分數常常反而變高，一律放寬會亂標
//!   （「再見了朋友」「做得很好」）。
//! - 詞組怎麼取（[`fix_phrase`]）：依斷詞結果取改到的那個詞；它只有一個字，或換回錯字後也是個詞
//!   （「哪邊」「那邊」）時，連同前後各一個詞一起取，才看得出該用哪個。斷詞由 AI 做
//!   （[`crate::ai::segment_prompt`]），不能用時改用詞庫（[`split_words`]）。比對時詞組的頭尾
//!   不能切穿句子裡的詞，除非改完明顯更通順（[`Habit::covers`]）。
//! - 自動改字（[`auto_fixes`]）：使用者定義的規則（[`AutoRule`]），以及可選的、套用夠多次的
//!   常修正錯字，不用按 Tab 就直接改。
//!
//! 每次組好的句子改變時在按鍵路徑上同步執行，只看組字區，查詢都是雜湊表。

use std::collections::HashMap;

use crate::engine::bopomofo::Dictionary;
use crate::engine::{Alt, AltKind, Fix, FixSlot, FixSource};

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
/// 近音候選（聲調不同、捲舌音互換、ㄣ／ㄥ 不分）比同音、同碼候選多要的分數。
pub const NEAR_EXTRA: f64 = 0.5;
/// 只看詞庫時要高出的分數（差一個字根的候選，以及學習紀錄讓標示消失時的其他候選）。以真實字根表與
/// 專案文件實測（`tests/near_code_measure.rs`）選定：再低誤標明顯變多。
pub const DICT_MIN_GAIN: f64 = 3.0;
/// 第一名和第二名候選的差距不到這個值就不修正。
pub const TIE_GAP: f64 = 0.2;
/// 句子中出現常修正的詞組（[`FixHabits`]）時放寬的門檻：
/// 換了不會明顯更不通順就提示。
pub const LEARNED_MIN_GAIN: f64 = -0.5;

/// 常修正的詞組切穿句子裡的詞時，換了要高出這麼多才算（見 [`Habit::covers`]）。用詞庫組出的句子實測：
/// 打錯的句子漏改從 11.8% 降到 7.8%，沒錯的句子約 0.9% 被動到。
const CUT_MIN_GAIN: f64 = 1.5;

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

/// 一個常修正的錯字，記成詞組：`from` 與 `to` 等長、只差一個字，例如「再家→在家」。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Habit {
    pub from: String,
    pub to: String,
    pub accepted: u32,
    pub rejected: u32,
    /// 只標示、不自動改：學的時候改的字後面沒有字，還沒打完的句子也會符合（「明天在→明天再」會誤改
    /// 正要打的「明天在家」）。
    pub mark_only: bool,
    /// 能否附給雲端 profile：只要有一次在不可用雲端的 App 中記錄就是 `false`。
    pub cloud_ok: bool,
}

impl Habit {
    /// 套用至少 [`AUTO_MIN_ACCEPTS`] 次且沒被拒絕過：可以自動改。
    pub fn is_proven(&self) -> bool {
        self.accepted >= AUTO_MIN_ACCEPTS && self.rejected == 0 && !self.mark_only
    }

    /// 句子 `chars` 第 `at` 個字換成 `to`，是否正是這個詞組的修正：詞組的其他字也要相同，而且
    /// 詞組的頭尾沒有切穿句子裡的詞（「以經→已經」不能動到「所以經常」）。錯字本身會打亂斷詞
    /// （「我以經常常去」切成「以/經常」），所以切穿時再看改完是否明顯更通順（[`CUT_MIN_GAIN`]）。
    pub fn covers(&self, chars: &[char], at: usize, to: char, phrases: &PhraseSet) -> bool {
        let Some((i, a, b)) = char_change(&self.from, &self.to) else {
            return false;
        };
        if b != to || at < i || chars.get(at) != Some(&a) {
            return false;
        }
        let start = at - i;
        let from: Vec<char> = self.from.chars().collect();
        if !chars[start..].starts_with(&from) {
            return false;
        }
        let end = start + from.len();
        if word_range(chars, start, end, phrases) == (start, end) {
            return true;
        }
        let total = |chars: &[char]| best_segmentation(chars, &|w: &str| phrases.score(w)).0;
        let mut fixed = chars.to_vec();
        fixed[at] = to;
        total(&fixed) - total(chars) >= CUT_MIN_GAIN
    }
}

/// 把 `chars[start..end]` 往兩邊補到詞庫斷詞的詞界。
fn word_range(chars: &[char], start: usize, end: usize, phrases: &PhraseSet) -> (usize, usize) {
    let (_, word_len) = best_segmentation(chars, &|w: &str| phrases.score(w));
    let (mut from, mut to) = (start, end);
    let mut i = 0;
    while i < chars.len() {
        let next = i + word_len[i];
        if i < start && start < next {
            from = i;
        }
        if i < end && end < next {
            to = next;
        }
        i = next;
    }
    (from, to)
}

/// 學到的常修正錯字要自動改（[`crate::config::Correction::auto_learned`]）時，至少要套用幾次、
/// 而且從沒被拒絕過。
pub const AUTO_MIN_ACCEPTS: u32 = 3;

/// 已生效的常修正錯字，依原字分組（由學習紀錄依次數決定哪些生效）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FixHabits(HashMap<char, Vec<Habit>>);

impl FixHabits {
    pub fn insert(&mut self, habit: Habit) {
        if let Some((_, from, _)) = char_change(&habit.from, &habit.to) {
            self.0.entry(from).or_default().push(habit);
        }
    }

    /// `text` 中有沒有常修正的錯字（不看前後文與改成什麼），先擋掉大多數不必逐一比對候選的位置。
    fn has_from(&self, text: &str) -> bool {
        text.chars().any(|c| self.0.contains_key(&c))
    }

    fn of(&self, from: char) -> impl Iterator<Item = &Habit> {
        self.0.get(&from).into_iter().flatten()
    }

    /// `from` 換成 `to` 改的那對字是否常修正（只差一個字，見 [`char_change`]），不看前後文。
    pub fn is_active(&self, from: &str, to: &str) -> bool {
        char_pair(from, to).is_some_and(|(a, b)| self.targets(a).contains(&b))
    }

    /// 句子 `chars` 第 `at` 個字換成 `to`，是否符合某個常修正的詞組。
    pub fn fits(&self, chars: &[char], at: usize, to: char, phrases: &PhraseSet) -> bool {
        self.of(chars[at]).any(|h| h.covers(chars, at, to, phrases))
    }

    /// 同 [`FixHabits::fits`]，而且那個詞組夠可靠（見 [`Habit::is_proven`]）：可以自動改。
    pub fn auto_ok(&self, chars: &[char], at: usize, to: char, phrases: &PhraseSet) -> bool {
        self.of(chars[at])
            .any(|h| h.is_proven() && h.covers(chars, at, to, phrases))
    }

    /// `from` 常被改成的字。
    pub fn targets(&self, from: char) -> Vec<char> {
        let mut out = Vec::new();
        for h in self.of(from) {
            if let Some((_, to)) = char_pair(&h.from, &h.to)
                && !out.contains(&to)
            {
                out.push(to);
            }
        }
        out
    }

    /// 全部生效的詞組，套用次數多的在前。
    pub fn all(&self) -> Vec<&Habit> {
        let mut out: Vec<&Habit> = self.0.values().flatten().collect();
        out.sort_by(|a, b| b.accepted.cmp(&a.accepted).then(a.from.cmp(&b.from)));
        out
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// 用詞庫斷詞（分數總和最高的切法，見 [`best_segmentation`]），AI 不能用時的替代。
pub fn split_words(sentence: &str, phrases: &PhraseSet) -> Vec<String> {
    let chars: Vec<char> = sentence.chars().collect();
    let (_, word_len) = best_segmentation(&chars, &|w: &str| phrases.score(w));
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        out.push(chars[i..i + word_len[i]].iter().collect());
        i += word_len[i];
    }
    out
}

/// 從改好的句子 `words`（已斷詞）取出要記住的詞組（規則見模組說明）：第 `at` 個字原本打成 `wrong`。
/// 前後的標點、英數不取；只有一個字又沒有前後文時看不出該怎麼用，回傳 `None`。次數由呼叫端填。
pub fn fix_phrase(words: &[String], at: usize, wrong: char, phrases: &PhraseSet) -> Option<Habit> {
    let mut start = 0;
    let i = words.iter().position(|w| {
        let end = start + w.chars().count();
        let found = at < end;
        if !found {
            start = end;
        }
        found
    })?;
    let word = &words[i];
    let single = word.chars().count() == 1;
    let right: Vec<char> = words.concat().chars().collect();
    let mut typed = right.clone();
    typed[at] = wrong;
    let mut end = start + word.chars().count();
    let wrong_word: String = typed[start..end].iter().collect();
    let mut mark_only = false;
    if single || phrases.contains(&wrong_word) {
        let han = |w: &&String| w.chars().all(|c| !c.is_ascii() && c.is_alphabetic());
        let before = i.checked_sub(1).and_then(|k| words.get(k)).filter(han);
        let after = words.get(i + 1).filter(han);
        if single && before.is_none() && after.is_none() {
            return None;
        }
        start -= before.map_or(0, |w| w.chars().count());
        end += after.map_or(0, |w| w.chars().count());
        mark_only = after.is_none();
    }
    // AI 和詞庫的切法不同時（「寄/出」與「寄出」）補到詞庫的詞界，之後比對時才對得上。
    let (start, end) = word_range(&typed, start, end, phrases);
    Some(Habit {
        from: typed[start..end].iter().collect(),
        to: right[start..end].iter().collect(),
        mark_only,
        ..Default::default()
    })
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

/// 要自動改的字：使用者定義的規則，以及（`learned` 時）句子中出現、套用夠多次的常修正詞組
/// （[`FixHabits::auto_ok`]）。每個改法都要能用該位置的候選做到（字根表可以換成表中有碼的字；
/// 注音只能換成同音、近音詞），做不到的整條規則略過。依位置排序，不重疊。
pub fn auto_fixes(
    composed: &str,
    slots: &[FixSlot],
    rules: &[AutoRule],
    habits: &FixHabits,
    phrases: &PhraseSet,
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
            if !habits.has_from(&slot.text) || out.iter().any(|o| o.start == slot.start) {
                continue;
            }
            let found = slot.alts.iter().find(|alt| {
                char_change(&slot.text, &alt.text).is_some_and(|(i, a, b)| {
                    let at = slot.start + i;
                    chars.get(at) == Some(&a) && habits.auto_ok(&chars, at, b, phrases)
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
    let best = |chars: &[char], slot| best_alt(chars, slot, &score, habits, phrases);
    // 還沒決定的位置與它目前最好的候選。
    let mut open: Vec<_> = slots
        .iter()
        .filter(|s| s.start + s.text.chars().count() <= chars.len())
        .map(|s| (s, best(&chars, s)))
        .collect();
    let fix = |slot: &FixSlot, to: &str| Fix {
        start: slot.start,
        from: slot.text.clone(),
        to: to.to_string(),
        source: FixSource::Local,
    };
    let mut out: Vec<Choice> = Vec::new();
    // 依序挑選：每輪取高出最多的位置套進句子，其他位置用改過的句子重新判斷。
    while let Some((i, (_, to))) = open
        .iter()
        .enumerate()
        .filter_map(|(i, (_, found))| found.map(|f| (i, f)))
        .max_by(|a, b| a.1.0.total_cmp(&b.1.0))
    {
        let chosen = fix(open.remove(i).0, to);
        let end = chosen.start + chosen.to.chars().count();
        chars.splice(chosen.start..end, chosen.to.chars());
        // 套用後不再夠格的修正：高出最多的留作另一個選擇，這些位置不再考慮。
        let mut displaced: Option<(f64, Fix)> = None;
        open.retain_mut(|(slot, found)| {
            // 看不到改動處的位置結果不變；常修正的詞組要看整句斷詞，一律重算。
            let slot_end = slot.start + slot.text.chars().count();
            let far = slot.start >= end + WINDOW || slot_end + WINDOW <= chosen.start;
            if far && !habits.has_from(&slot.text) {
                return true;
            }
            let old = std::mem::replace(found, best(&chars, slot));
            match old {
                Some((gain, to)) if found.is_none() => {
                    if displaced.as_ref().is_none_or(|(most, _)| gain >= *most) {
                        displaced = Some((gain, fix(slot, to)));
                    }
                    false
                }
                _ => true,
            }
        });
        out.push(Choice {
            fix: chosen,
            alt: displaced.map(|(_, f)| f),
        });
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
    phrases: &PhraseSet,
) -> Option<(f64, &'a str)> {
    let len = slot.text.chars().count();
    let end = slot.start + len;
    let left = &chars[slot.start.saturating_sub(WINDOW)..slot.start];
    let right = &chars[end..(end + WINDOW).min(chars.len())];
    let mid: Vec<char> = slot.text.chars().collect();
    let original = [left, &mid, right].concat();
    let (base, _) = best_segmentation(&original, score);
    let dict_score = |w: &str| phrases.score(w);
    let (dict_base, dict_len) = best_segmentation(&original, &dict_score);
    let has_habits = habits.has_from(&slot.text);
    let mut fixed = original.clone();
    // 候選夠不夠格；`sure` 表示不管候選種類與常修正的詞組，一律用差一個字根的條件只看詞庫。
    let mut judge = |alt: &'a Alt, sure: bool| {
        // 常修正的錯字要整個詞組都符合才放寬。
        let habit = !sure
            && has_habits
            && char_change(&slot.text, &alt.text).is_some_and(|(i, a, b)| {
                let at = slot.start + i;
                chars.get(at) == Some(&a) && habits.fits(chars, at, b, phrases)
            });
        let near_code = alt.kind == AltKind::NearCode && !habit;
        let dict_only = near_code || sure;
        for (c, new) in fixed[left.len()..].iter_mut().zip(alt.text.chars()) {
            *c = new;
        }
        let changed = |i: &usize| fixed[*i] != original[*i];
        let mut changed = (left.len()..left.len() + len).filter(changed);
        if dict_only && !changed.clone().all(|i| dict_len[i] == 1) {
            return None;
        }
        let score: &dyn Fn(&str) -> Option<f64> = if dict_only { &dict_score } else { score };
        let base = if dict_only { dict_base } else { base };
        // 大多數候選附近湊不出詞，先查這個，不必都算切法。
        if !habit && !changed.clone().all(|i| in_any_word(&fixed, i, score)) {
            return None;
        }
        let (alt_score, word_len) = best_segmentation(&fixed, &score);
        let gain = alt_score - base;
        // 改到的字都要落在 2 字以上的詞裡：否則只是在比單字常用度（「台泥」會被改成「台你」）。
        let in_words = changed.all(|i| word_len[i] >= 2);
        let need = match alt.kind {
            _ if habit => LEARNED_MIN_GAIN,
            _ if dict_only => DICT_MIN_GAIN,
            AltKind::NearHomophone => MIN_GAIN + NEAR_EXTRA,
            _ => MIN_GAIN,
        };
        // 常修正的錯字是使用者自己的習慣，不受「要組成詞」限制。
        (gain >= need && (habit || in_words)).then_some(Candidate {
            margin: gain - need,
            text: &alt.text,
            habit,
            near_code,
        })
    };
    let alts = || {
        let same_len = |alt: &&Alt| alt.text.chars().count() == len;
        slot.alts.iter().filter(same_len)
    };
    let mut ranked: Vec<Candidate> = alts().filter_map(|alt| judge(alt, false)).collect();
    // 學習紀錄讓原句變通順，除了差一個字根的以外都不夠格：再看只看詞庫是不是很確定。
    if base > dict_base && ranked.iter().all(|c| c.near_code) {
        // 換字後的句子正好會被反方向的常修正詞組（「應該→因該」）改回來：是使用者要的字，不列。
        let undone = |alt: &Alt| {
            habits.has_from(&alt.text)
                && char_change(&alt.text, &slot.text).is_some_and(|(i, a, b)| {
                    let at = slot.start + i;
                    let mut fixed = chars.to_vec();
                    fixed[at] = a;
                    habits.fits(&fixed, at, b, phrases)
                })
        };
        let others = alts().filter(|alt| alt.kind != AltKind::NearCode && !undone(alt));
        ranked.extend(others.filter_map(|alt| judge(alt, true)));
    }
    ranked.sort_by(|a, b| b.margin.total_cmp(&a.margin));
    clear_winner(&ranked).or_else(|| {
        ranked.retain(|c| !c.near_code);
        clear_winner(&ranked)
    })
}

/// `chars` 第 `at` 個字是否在某個 2 字以上的詞裡（不管整段怎麼切）。
fn in_any_word(chars: &[char], at: usize, score: &dyn Fn(&str) -> Option<f64>) -> bool {
    let mut word = String::new();
    (2..=MAX_WORD).any(|len| {
        ((at + 1).saturating_sub(len)..=at).any(|start| {
            chars.get(start..start + len).is_some_and(|w| {
                word.clear();
                word.extend(w);
                score(&word).is_some()
            })
        })
    })
}

/// 一個夠格的候選。
struct Candidate<'a> {
    /// 超過門檻多少。
    margin: f64,
    text: &'a str,
    /// 是否為常修正的錯字。
    habit: bool,
    /// 差一個字根的候選（符合常修正的詞組時不算）。
    near_code: bool,
}

/// 由高到低排好的候選中的第一名；和第二名差不到 [`TIE_GAP`] 時回傳 `None`。
fn clear_winner<'a>(ranked: &[Candidate<'a>]) -> Option<(f64, &'a str)> {
    let best = ranked.first()?;
    // 常修正的錯字是使用者自己的習慣，和其他候選分數接近時也照樣提示。
    let tied = !best.habit
        && ranked
            .get(1)
            .is_some_and(|second| best.margin - second.margin < TIE_GAP);
    (!tied).then_some((best.margin, best.text))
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
    let mut word = String::new();
    for end in 1..=n {
        for len in 1..=MAX_WORD.min(end) {
            let start = end - len;
            word.clear();
            word.extend(&chars[start..end]);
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
    const CODE: AltKind = AltKind::NearCode;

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
    fn near_code_needs_a_lone_char_and_a_big_gain() {
        let slots = [slot(1, "乙", &[("丙", CODE)])];
        let single = [("甲", -3.0), ("乙", -3.0), ("丙", -3.0), ("丁", -3.0)];
        let with = |more: &[(&str, f64)]| scored(&[&single, more].concat());
        let hit = [(1, "丙".to_string())];
        assert_eq!(fixes("甲乙", &slots, &with(&[("甲丙", -2.9)])), hit);
        assert!(fixes("甲乙", &slots, &with(&[("甲丙", -3.1)])).is_empty());
        // 換掉後高出 3.4，但原字和鄰字組成了詞。
        let word = with(&[("甲丙", -2.0), ("乙丁", -5.4)]);
        assert!(fixes("甲乙丁", &slots, &word).is_empty());
        assert_eq!(fixes("甲乙丁", &slots, &with(&[("甲丙", -2.0)])), hit);
        // 換了沒有組成詞，只是單字比較常用。
        let rare = scored(&[("甲", -3.0), ("乙", -7.0), ("丙", -2.0)]);
        assert!(fixes("甲乙", &slots, &rare).is_empty());
    }

    #[test]
    fn near_code_ignores_learned_texts() {
        let slots = [slot(1, "乙", &[("丙", CODE)])];
        let marks = |p: &PhraseSet, learned: &str, habits: &FixHabits| {
            let mut l = PhraseSet::default();
            l.add(learned);
            local_fixes("甲乙", &slots, p, &l, habits).len()
        };
        let none = FixHabits::default();
        let p = scored(&[("甲", -3.0), ("乙", -3.0), ("丙", -3.0), ("甲丙", -2.9)]);
        assert_eq!(marks(&p, "甲乙", &none), 1, "送出過的錯字仍要標");
        let p = scored(&[("甲", -5.0), ("乙", -5.0), ("丙", -5.0)]);
        assert_eq!(marks(&p, "甲丙", &none), 0, "只有學習紀錄有的詞不算");
        // 記過的詞組照樣放寬，和其他候選一樣看學習紀錄。學會之前要把改好的句子送出，所以學習紀錄裡
        // 除了送出過的錯字，也有改好的，兩邊分數相當，仍要標。
        let p = scored(&[("甲", -3.0), ("乙", -3.0), ("丙", -3.0), ("甲丙", -5.0)]);
        assert_eq!(marks(&p, "甲乙", &none), 0);
        assert_eq!(marks(&p, "甲乙，甲丙", &habits("甲乙", "甲丙")), 1);
    }

    /// 句子 `learned` 送出過（在學習紀錄裡）再打一次時，位置 `slot` 標成什麼。
    fn after_learning(
        p: &PhraseSet,
        learned: &str,
        slot: FixSlot,
        habits: &FixHabits,
    ) -> Vec<String> {
        let mut l = PhraseSet::default();
        l.add(learned);
        let got = local_fixes(learned, &[slot], p, &l, habits);
        got.into_iter().map(|c| c.fix.to).collect()
    }

    const ABC: [(&str, f64); 4] = [("甲", -3.0), ("乙", -3.0), ("丙", -3.0), ("丁", -3.0)];

    #[test]
    fn sent_typo_is_still_marked_when_the_dictionary_is_sure() {
        let none = FixHabits::default();
        let got = |more: &[(&str, f64)], alts: &[(&str, AltKind)]| {
            let p = scored(&[&ABC, more].concat());
            after_learning(&p, "甲乙", slot(1, "乙", alts), &none)
        };
        for kind in [SOUND, NEAR, SAME] {
            assert_eq!(got(&[("甲丙", -2.9)], &[("丙", kind)]), ["丙"]);
            assert!(
                got(&[("甲丙", -3.1)], &[("丙", kind)]).is_empty(),
                "不夠確定"
            );
        }
        // 原字在詞庫裡和鄰字組成詞：高出 3.2 也不算。
        assert!(got(&[("甲乙", -5.9), ("甲丙", -2.7)], &[("丙", SOUND)]).is_empty());
        // 換了沒有組成詞（「甲戊」太少用），只是單字比較常用。
        assert!(got(&[("戊", 0.0), ("甲戊", -9.0)], &[("戊", SOUND)]).is_empty());
        // 彼此平手不標；和差一個字根的平手時標讀音像的。
        let tie = [("甲丙", -2.7), ("甲丁", -2.7)];
        assert!(got(&tie, &[("丙", SOUND), ("丁", SOUND)]).is_empty());
        assert_eq!(got(&tie, &[("丙", SOUND), ("丁", CODE)]), ["丙"]);
    }

    #[test]
    fn sent_typo_check_applies_to_changed_chars_of_a_word_slot() {
        // 注音的位置是整個詞：學過的「甲乙」只有「乙」要換，「乙」在詞庫裡要是單獨一個字。
        let none = FixHabits::default();
        let word = || slot(0, "甲乙", &[("甲丙", NEAR)]);
        let p = scored(&[&ABC[..], &[("甲丙", -2.9)]].concat());
        assert_eq!(after_learning(&p, "甲乙", word(), &none), ["甲丙"]);
        let p = scored(&[&ABC[..], &[("甲乙", -5.9), ("甲丙", -2.7)]].concat());
        assert!(after_learning(&p, "甲乙", word(), &none).is_empty());
        // 沒改到的「甲」和前面組成詞不影響。
        let p = scored(&[&ABC[..], &[("戊", -3.0), ("戊甲", -5.0), ("甲丙", -1.9)]].concat());
        let word = slot(1, "甲乙", &[("甲丙", NEAR)]);
        assert_eq!(after_learning(&p, "戊甲乙", word, &none), ["甲丙"]);
    }

    #[test]
    fn dictionary_check_does_not_override_learned_words_or_habits() {
        // 「丁」看學習紀錄（「戊甲丁」）就夠格，高出門檻 0.1；只看詞庫高出 0.2 的「丙」不能和它搶。
        let p = scored(&[
            ("戊", -3.0),
            ("甲", -3.0),
            ("乙", -1.1),
            ("丙", -5.0),
            ("丁", -5.0),
            ("甲丙", -0.9),
        ]);
        let marks = |learned: &[&str]| -> Vec<String> {
            let mut l = PhraseSet::default();
            learned.iter().for_each(|t| l.add(t));
            let slots = [slot(2, "乙", &[("丙", SOUND), ("丁", SOUND)])];
            let got = local_fixes("戊甲乙", &slots, &p, &l, &FixHabits::default());
            got.into_iter().map(|c| c.fix.to).collect()
        };
        assert_eq!(marks(&["戊甲"]), ["丙"]);
        assert_eq!(marks(&["戊甲", "戊甲丁"]), ["丁"]);
        // 常修正的詞組換了明顯更不通順（學習紀錄讓原句變通順）：不能改用詞庫分數放寬門檻。
        let p = scored(&[&ABC[..], &[("甲丙", -5.0)]].concat());
        let habits = habits("甲乙", "甲丙");
        let alts = slot(1, "乙", &[("丙", SOUND)]);
        assert!(after_learning(&p, "甲乙", alts, &habits).is_empty());
    }

    #[test]
    fn learned_words_missing_from_the_dictionary_do_not_mark_each_other() {
        let p = scored(&[("甲", -5.0), ("乙", -5.0), ("丙", -5.0)]);
        let mut learned = PhraseSet::default();
        learned.add("甲乙");
        learned.add("甲丙");
        for (text, from, to) in [("甲乙", "乙", "丙"), ("甲丙", "丙", "乙")] {
            let slots = [slot(1, from, &[(to, SOUND)])];
            let got = local_fixes(text, &slots, &p, &learned, &FixHabits::default());
            assert!(got.is_empty(), "{text}");
        }
    }

    #[test]
    fn near_code_habit_counts_learned_words_on_both_sides() {
        // 「金土」只在學習紀錄：原句和換字後都算它是詞，差距只看「日木→日火」（低 2，不標）。
        let p = scored(&[
            ("金", -3.0),
            ("土", -3.0),
            ("日", -3.0),
            ("木", -3.0),
            ("火", -3.0),
            ("日木", -4.0),
        ]);
        let mut learned = PhraseSet::default();
        learned.add("金土");
        let slots = [slot(3, "木", &[("火", CODE)])];
        let habits = habits("日木", "日火");
        assert!(local_fixes("金土日木", &slots, &p, &learned, &habits).is_empty());
    }

    #[test]
    fn near_code_habit_applies_inside_a_word() {
        // 「乙丁」是詞：一般不標，記過「乙丁→丙丁」就標。
        let p = scored(&[
            ("甲", -3.0),
            ("乙", -3.0),
            ("丙", -3.0),
            ("丁", -3.0),
            ("乙丁", -5.4),
            ("丙丁", -2.0),
        ]);
        let slots = [slot(1, "乙", &[("丙", CODE)])];
        assert!(fixes("甲乙丁", &slots, &p).is_empty());
        let habits = habits("乙丁", "丙丁");
        let got = local_fixes("甲乙丁", &slots, &p, &PhraseSet::default(), &habits);
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn far_fix_can_make_a_habit_apply() {
        // 「一二三」蓋住詞組「三己」的開頭，詞組不成立；「木→火」後改切成「火一二｜三」才成立。
        // 兩個位置隔了 WINDOW 個字，彼此都不在對方看的範圍內。
        let p = scored(&[
            ("木", -3.0),
            ("三", -3.0),
            ("己", -3.0),
            ("庚", -3.0),
            ("一二三", -4.0),
            ("火一二", -1.0),
        ]);
        let slots = [
            slot(0, "木", &[("火", SAME)]),
            slot(4, "己", &[("庚", SAME)]),
        ];
        let marks = |slots: &[FixSlot]| -> Vec<(usize, String)> {
            let habits = habits("三己", "三庚");
            local_fixes("木一二三己", slots, &p, &PhraseSet::default(), &habits)
                .into_iter()
                .map(|c| (c.fix.start, c.fix.to))
                .collect()
        };
        assert!(marks(&slots[1..]).is_empty());
        assert_eq!(marks(&slots), [(0, "火".into()), (4, "庚".into())]);
    }

    #[test]
    fn near_code_ties_do_not_hide_other_fixes() {
        let single = [("甲", -3.0), ("乙", -3.0)];
        let got = |words: &[(&str, f64)], alts: &[(&str, AltKind)]| {
            let p = scored(&[&single, words].concat());
            let found = fixes("甲乙", &[slot(1, "乙", alts)], &p);
            found.first().map(|(_, to)| to.clone())
        };
        // 超過門檻的分數一樣多（同碼高出 1.5、差一個字根高出 3.5）：留原本會標的。
        let tie = [("甲丙", -4.5), ("甲丁", -2.5)];
        let both = [("丙", SAME), ("丁", CODE)];
        assert_eq!(got(&tie, &both), Some("丙".into()));
        // 差一個字根的彼此平手：也退回原本會標的；沒有就不標。
        let two = [("甲丙", -4.5), ("甲丁", -2.0), ("甲戊", -2.0)];
        let three = [("丙", SAME), ("丁", CODE), ("戊", CODE)];
        assert_eq!(got(&two, &three), Some("丙".into()));
        assert_eq!(got(&two, &three[1..]), None);
        // 明顯較好時標差一個字根的。
        assert_eq!(
            got(&[("甲丙", -4.5), ("甲丁", -2.0)], &both),
            Some("丁".into())
        );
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

    /// 詞組 `from` → `to`，套用 2 次。
    fn habits(from: &str, to: &str) -> FixHabits {
        counted(from, to, 2, 0)
    }

    fn counted(from: &str, to: &str, accepted: u32, rejected: u32) -> FixHabits {
        let mut h = FixHabits::default();
        h.insert(Habit {
            from: from.into(),
            to: to.into(),
            accepted,
            rejected,
            mark_only: false,
            cloud_ok: true,
        });
        h
    }

    fn words(text: &str) -> Vec<String> {
        text.split('/').map(String::from).collect()
    }

    #[test]
    fn fix_phrase_follows_word_boundaries() {
        let p = scored(&[("哪邊", -5.0), ("那邊", -5.0)]);
        let got = |text: &str, at: usize, wrong: char| {
            fix_phrase(&words(text), at, wrong, &p).map(|h| (h.from, h.to, h.mark_only))
        };
        let want = |from: &str, to: &str, mark_only| Some((from.into(), to.into(), mark_only));
        // 兩字以上的詞：只記那個詞。
        assert_eq!(
            got("我/明天/在家/工作", 3, '再'),
            want("再家", "在家", false)
        );
        assert_eq!(got("我/已經/收到/信", 1, '以'), want("以經", "已經", false));
        // 單字詞：連同前後的詞。
        assert_eq!(
            got("這個/下次/再/說/吧", 4, '在'),
            want("下次在說", "下次再說", false)
        );
        // 換回錯字也是個詞：同樣要看前後。
        assert_eq!(
            got("客戶/那邊/有/問題", 2, '哪'),
            want("客戶哪邊有", "客戶那邊有", false)
        );
        // 後面沒有字：只標示。標點、英數不算前後文。
        assert_eq!(
            got("那/就/明天/再/，", 4, '在'),
            want("明天在", "明天再", true)
        );
        assert_eq!(got("再", 0, '在'), None);
        assert_eq!(got("，/再/A", 1, '在'), None);
    }

    #[test]
    fn split_words_uses_the_dictionary() {
        let p = scored(&[("明天", -4.0), ("在家", -4.0), ("我", -3.0)]);
        assert_eq!(split_words("我明天在家", &p), ["我", "明天", "在家"]);
        assert!(split_words("", &p).is_empty());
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
            &habits("我再家", "我在家"),
        );
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].fix.to, "在");
        // 方向要對：學到的是「在→再」時不放寬。
        let got = local_fixes(
            "我再家",
            &slots,
            &p,
            &PhraseSet::default(),
            &habits("我在家", "我再家"),
        );
        assert!(got.is_empty());
    }

    #[test]
    fn habits_need_the_whole_phrase() {
        let p = scored(&[
            ("我", -3.0),
            ("再", -3.0),
            ("在", -3.1),
            ("家", -3.0),
            ("他", -3.0),
        ]);
        let slots = [slot(1, "再", &[("在", SOUND)])];
        let got = |from: &str, to: &str| {
            let h = habits(from, to);
            local_fixes("我再家", &slots, &p, &PhraseSet::default(), &h).len()
        };
        assert_eq!(got("我再家", "我在家"), 1);
        assert_eq!(got("再家", "在家"), 1);
        assert_eq!(got("他再家", "他在家"), 0, "前面不同");
        assert_eq!(got("我再說", "我在說"), 0, "後面不同");
        assert_eq!(got("再家裡", "在家裡"), 0, "句子比詞組短");
    }

    #[test]
    fn habits_do_not_fix_what_reads_clearly_worse() {
        // 「再說」是詞：換成「在」明顯更不通順，即使常修正也不提示。
        let p = scored(&[("再說", -3.0), ("再", -3.0), ("在", -3.0), ("說", -3.0)]);
        let slots = [slot(0, "再", &[("在", SOUND)])];
        let got = local_fixes(
            "再說",
            &slots,
            &p,
            &PhraseSet::default(),
            &habits("再說", "在說"),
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
            &habits("日木", "日東"),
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
            &habits("想信", "相信"),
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
        let got = auto_fixes(
            "我再家的",
            &slots,
            &rules,
            &FixHabits::default(),
            &PhraseSet::default(),
            false,
        );
        let got: Vec<(usize, &str)> = got.iter().map(|f| (f.start, f.to.as_str())).collect();
        assert_eq!(got, [(1, "在")]);
        // 規則的前後字不吻合就不改。
        assert!(
            auto_fixes(
                "他再家",
                &slots,
                &rules,
                &FixHabits::default(),
                &PhraseSet::default(),
                false
            )
            .is_empty()
        );
        // 注音的位置是詞：詞裡落在規則範圍內的字換掉，其他不動。
        let rules = parse_auto_rules(&["想信→相信".into()]);
        let slots = [slot(0, "想信", &[("相信", NEAR)])];
        let got = auto_fixes(
            "想信你",
            &slots,
            &rules,
            &FixHabits::default(),
            &PhraseSet::default(),
            false,
        );
        assert_eq!(got[0].to, "相信");
    }

    #[test]
    fn auto_fixes_from_habits_need_option_context_and_clean_record() {
        let slots = [slot(1, "再", &[("在", SOUND)])];
        let none: [AutoRule; 0] = [];
        let learned = |accepted, rejected| counted("我再家", "我在家", accepted, rejected);
        let count = |h: &FixHabits, text: &str, on: bool| {
            auto_fixes(text, &slots, &none, h, &PhraseSet::default(), on).len()
        };
        assert_eq!(count(&learned(3, 0), "我再家", false), 0, "沒開啟");
        assert_eq!(count(&learned(3, 0), "我再家", true), 1);
        assert_eq!(count(&learned(3, 0), "他再家", true), 0, "詞組不同");
        assert_eq!(count(&learned(2, 0), "我再家", true), 0, "次數不夠");
        assert_eq!(count(&learned(5, 1), "我再家", true), 0, "被拒絕過");
        let mut open = FixHabits::default();
        open.insert(Habit {
            mark_only: true,
            ..learned(5, 0).all()[0].clone()
        });
        assert_eq!(count(&open, "我再家", true), 0, "只標示的");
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
