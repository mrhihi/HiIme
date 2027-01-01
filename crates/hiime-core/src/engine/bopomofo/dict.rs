//! 注音詞庫與組句（讀音 lattice 上的 Viterbi）。
//!
//! 詞庫檔格式（與 McBopomofo 建好的 `data.txt` 相同）：每行 `讀音 詞 分數`，以空白分隔。
//! - 讀音為注音音節，多音節以 `-` 連接，例：`ㄋㄧˇ-ㄏㄠˇ 你好 -5.08871408`。
//! - 分數是 log10 機率（unigram），越大越常用。
//! - `#` 開頭為註解；讀音以 `_` 開頭（標點等控制項）與 `MACRO@` 詞（日期巨集）略過。
//!
//! 詞語檔的詞（見 [`crate::words`]）：
//! - 使用者詞以 [`Dictionary::add_words`] 加進來，照常參與組句。
//! - 內建詞以 [`Dictionary::add_candidate_words`] 加進來，只當候選：不參與組句（常選而成為預設的除外，
//!   見 [`Dictionary::walk`]），也不當錯字修正的同音、近音候選；錯字修正經 `extra_scores`（[`Dictionary::scored_words`]）仍認得它們。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::{fs, io};

use crate::engine::{Pick, Preferred};
use crate::words::WordList;

/// 詞庫裡找不到單一音節時的保底分數（正常輸入不會發生，見 [`Dictionary::walk`]）。
const MISSING_SCORE: f64 = -99.0;

/// 使用者詞語的分數，照常參與組句。
pub const USER_WORD_SCORE: f64 = -4.5;
/// 只當候選的詞（內建詞語）給錯字修正判斷用的分數；這些詞不參與組句。要夠高，打出「台尼」
/// （台 -2.87、尼 -4.06）時錯字修正才會提示「尼→泥」（換成台泥要高出 1.0 以上）。
const CANDIDATE_WORD_SCORE: f64 = -5.5;
/// 多音節常選詞比原本的組句結果多出的分數，乘以音節數平方（見 [`Dictionary::walk`]）。只用來贏過同分，
/// 要遠小於詞庫分數的差距。
const PREFERRED_BONUS: f64 = 1e-6;
/// 推導讀音時最多列出幾種組合，超過就只取每個字最常用的讀音。
const MAX_DERIVED_READINGS: usize = 16;

/// 讀音序列上的一段：從第 `start` 個音節起、共 `len` 個音節，對應到 `phrase`。
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub start: usize,
    pub len: usize,
    pub phrase: String,
    /// 使用者從候選清單選的（不是組句或錯字修正的結果）。
    pub explicit: bool,
}

impl Node {
    pub fn overlaps(&self, start: usize, end: usize) -> bool {
        self.start < end && start < self.start + self.len
    }
}

#[derive(Debug, Default)]
pub struct Dictionary {
    /// 讀音（`-` 連接）→ 詞與分數，依分數由高到低排序。
    entries: HashMap<String, Vec<(String, f64)>>,
    /// `entries` 中單一音節的拼寫（讀音去掉聲調），見 [`Self::has_spelling`]。
    spellings: HashSet<String>,
    /// 詞庫中最長詞的音節數，限制 lattice 的邊長。
    max_len: usize,
    /// 只當候選的詞（內建詞語）：讀音 → 詞。組句（[`Self::walk`]）與錯字修正的同音、近音候選都不用，
    /// 叫候選時排在同讀音的一般詞之後。
    candidate_only: HashMap<String, Vec<String>>,
    /// 不在 `entries` 裡、但錯字修正要認得的詞語檔詞與分數（見 [`Self::scored_words`]）：
    /// 只當候選的詞，以及推導不出讀音（有字不在詞庫裡）的詞。
    extra_scores: HashMap<String, f64>,
}

impl Dictionary {
    pub fn load(path: &Path) -> io::Result<Self> {
        Ok(Self::parse(&fs::read_to_string(path)?))
    }

    pub fn parse(text: &str) -> Self {
        let mut dict = Self::default();
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let (Some(reading), Some(phrase), Some(score), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if reading.starts_with('#') || reading.starts_with('_') || phrase.starts_with("MACRO@")
            {
                continue;
            }
            let Ok(score) = score.parse::<f64>() else {
                continue;
            };
            dict.max_len = dict.max_len.max(reading.split('-').count());
            dict.add_spelling(reading);
            dict.entries
                .entry(reading.to_string())
                .or_default()
                .push((phrase.to_string(), score));
        }
        for list in dict.entries.values_mut() {
            list.sort_by(|a, b| b.1.total_cmp(&a.1));
        }
        dict
    }

    /// 把使用者詞語加進詞庫，分數是 `score`（[`USER_WORD_SCORE`]），照常參與組句。
    /// 同一讀音下已有同一個詞時不覆蓋分數。
    ///
    /// 讀音：有讀音覆蓋就用它；否則用各字的單字讀音做組合（破音字列出所有組合，最多
    /// [`MAX_DERIVED_READINGS`] 組，超過只取每字最常用的讀音）。有字查不到讀音時不進注音候選，
    /// 只記在 [`Self::scored_words`] 給錯字修正用。
    pub fn add_words(&mut self, list: &WordList, score: f64) {
        self.add(list, Some(score));
    }

    /// 把內建詞語加進詞庫，只當候選：不參與組句，也不當錯字修正的同音、近音候選（避免把一般文字
    /// 組成或標向公司名），錯字修正仍認得它們。讀音規則同 [`Self::add_words`]；同一讀音下已有同一個詞
    /// （例如使用者詞）時不加，所以要先加使用者詞。
    pub fn add_candidate_words(&mut self, list: &WordList) {
        self.add(list, None);
    }

    /// `score` 是 `None` 時只當候選。
    fn add(&mut self, list: &WordList, score: Option<f64>) {
        let chars = self.char_readings();
        for word in &list.words {
            let readings = match &word.reading {
                Some(r) => vec![r.clone()],
                None => derive_readings(&word.text, &chars),
            };
            if readings.is_empty() || score.is_none() {
                self.extra_scores
                    .entry(word.text.clone())
                    .or_insert(score.unwrap_or(CANDIDATE_WORD_SCORE));
            }
            for reading in readings {
                if self
                    .entries
                    .get(&reading)
                    .is_some_and(|l| l.iter().any(|(p, _)| *p == word.text))
                {
                    continue;
                }
                self.max_len = self.max_len.max(reading.split('-').count());
                match score {
                    Some(score) => {
                        self.add_spelling(&reading);
                        let list = self.entries.entry(reading).or_default();
                        let at = list.partition_point(|(_, s)| *s >= score);
                        list.insert(at, (word.text.clone(), score));
                    }
                    None => {
                        let list = self.candidate_only.entry(reading).or_default();
                        if !list.contains(&word.text) {
                            list.push(word.text.clone());
                        }
                    }
                }
            }
        }
    }

    /// 每個單字的讀音，依該字在各讀音下的分數由高到低（第一個是最常用的讀音）。
    fn char_readings(&self) -> HashMap<char, Vec<String>> {
        let mut scored: HashMap<char, Vec<(&str, f64)>> = HashMap::new();
        for (reading, list) in self.single_syllables() {
            for (phrase, score) in list {
                let mut it = phrase.chars();
                if let (Some(c), None) = (it.next(), it.next()) {
                    scored.entry(c).or_default().push((reading, *score));
                }
            }
        }
        scored
            .into_iter()
            .map(|(c, mut list)| {
                list.sort_by(|a, b| b.1.total_cmp(&a.1));
                (c, list.into_iter().map(|(r, _)| r.to_string()).collect())
            })
            .collect()
    }

    /// 這個單一音節讀音是否在詞庫中。只當候選的詞不算：它的讀音沒有一般詞可以組句。
    pub fn has_reading(&self, reading: &str) -> bool {
        self.entries.contains_key(reading)
    }

    /// 這個單一音節拼寫（不含聲調）是否有任一聲調在詞庫中；範圍同 [`Self::has_reading`]。
    pub(super) fn has_spelling(&self, spelling: &str) -> bool {
        self.spellings.contains(spelling)
    }

    /// 記下單一音節讀音的拼寫；多音節的略過。
    fn add_spelling(&mut self, reading: &str) {
        if !reading.contains('-') {
            let spelling = reading.trim_end_matches(['ˊ', 'ˇ', 'ˋ', '˙']);
            self.spellings.insert(spelling.to_string());
        }
    }

    /// 所有詞與分數（不含讀音），同一個詞可能因多種讀音出現多次；也包含只當候選與推導不出讀音的詞語檔詞。
    pub fn scored_words(&self) -> impl Iterator<Item = (&str, f64)> {
        self.entries
            .values()
            .flat_map(|list| list.iter().map(|(phrase, score)| (phrase.as_str(), *score)))
            .chain(self.extra_scores.iter().map(|(w, s)| (w.as_str(), *s)))
    }

    /// 單一音節的讀音與它的詞（依分數由高到低）。
    pub fn single_syllables(&self) -> impl Iterator<Item = (&str, &[(String, f64)])> {
        self.entries
            .iter()
            .filter(|(r, _)| !r.contains('-'))
            .map(|(r, list)| (r.as_str(), list.as_slice()))
    }

    /// 這段讀音的詞，依分數由高到低。
    pub(super) fn phrases(&self, readings: &[String]) -> &[(String, f64)] {
        self.entries
            .get(&readings.join("-"))
            .map_or(&[], |v| v.as_slice())
    }

    /// 用 Viterbi 找出分數總和最高的分詞與選詞。
    ///
    /// `pins` 是使用者已選定的詞：與某個 pin 重疊的邊只允許剛好是該 pin 本身，
    /// 所以結果一定包含所有 pin。每個單一音節都保證有邊（詞庫查不到時以讀音本身保底），
    /// 因此一定找得到完整路徑。
    ///
    /// `preferred` 是常選的詞，取代同一段讀音原本的組句結果（pin 仍優先）；已不在該讀音的候選中時忽略。
    /// - 單音節沿用第一名的分數，斷詞不變。
    /// - 多音節的分數是單獨這段讀音原本的最佳總分，再加一點點（[`PREFERRED_BONUS`]）：拆開分數較高的詞與
    ///   原本只當候選的詞都組得出來，又不會搶走鄰近的字。長的加得多，才不會輸給裡面較短的常選詞。
    pub fn walk(&self, readings: &[String], pins: &[Node], preferred: &Preferred) -> Vec<Node> {
        self.best_path(readings, pins, preferred).1
    }

    /// `phrase` 是否在這段讀音的候選中（含只當候選的詞）。
    fn has_phrase(&self, key: &str, phrase: &String) -> bool {
        let entries = self.entries.get(key);
        entries.is_some_and(|l| l.iter().any(|(p, _)| p == phrase))
            || self
                .candidate_only
                .get(key)
                .is_some_and(|l| l.contains(phrase))
    }

    /// [`Self::walk`] 的總分與結果。
    fn best_path(
        &self,
        readings: &[String],
        pins: &[Node],
        preferred: &Preferred,
    ) -> (f64, Vec<Node>) {
        let n = readings.len();
        // scores[i]／best[i]：覆蓋前 i 個音節的最高總分與該路徑的最後一段。
        let mut scores = vec![f64::NEG_INFINITY; n + 1];
        let mut best: Vec<Option<Node>> = vec![None; n + 1];
        scores[0] = 0.0;
        for end in 1..=n {
            for len in 1..=self.max_len.max(1).min(end) {
                let start = end - len;
                if scores[start] == f64::NEG_INFINITY {
                    continue;
                }
                let edge = match pins.iter().find(|p| p.overlaps(start, end)) {
                    Some(pin) if pin.start == start && pin.len == len => {
                        Some((&pin.phrase, 0.0, pin.explicit))
                    }
                    Some(_) => None,
                    None => {
                        let key = readings[start..end].join("-");
                        let first = self.entries.get(&key).and_then(|l| l.first());
                        let learned = preferred.get(&key).filter(|p| self.has_phrase(&key, p));
                        match (learned, first) {
                            (Some(phrase), _) if len > 1 => {
                                let span = &readings[start..end];
                                let (score, _) = self.best_path(span, &[], &Preferred::new());
                                let bonus = PREFERRED_BONUS * (len * len) as f64;
                                Some((phrase, score + bonus, false))
                            }
                            (learned, Some((phrase, score))) => {
                                Some((learned.unwrap_or(phrase), *score, false))
                            }
                            (_, None) if len == 1 => Some((&readings[start], MISSING_SCORE, false)),
                            (_, None) => None,
                        }
                    }
                };
                let Some((phrase, score, explicit)) = edge else {
                    continue;
                };
                let total = scores[start] + score;
                if total > scores[end] {
                    scores[end] = total;
                    best[end] = Some(Node {
                        start,
                        len,
                        phrase: phrase.clone(),
                        explicit,
                    });
                }
            }
        }
        let mut nodes = Vec::new();
        let mut end = n;
        while let Some(node) = best[end].take() {
            end = node.start;
            nodes.push(node);
        }
        nodes.reverse();
        (scores[n], nodes)
    }

    /// 送出組句結果 `nodes` 時要計次的字詞：對齊詞界、長度不超過最長詞的每一段讀音。跨好幾個詞的也算，
    /// 「台泥」改回「台」＋「尼」時才會算進同一組。原預設是單獨這段讀音的組句結果，不受固定的詞、
    /// 常選的詞與前後文影響。只有剛好是使用者選的那個詞才算明確選字。
    pub(super) fn picks(&self, readings: &[String], nodes: &[Node]) -> Vec<Pick> {
        let mut out = Vec::new();
        for (i, first) in nodes.iter().enumerate() {
            let mut text = String::new();
            for (j, node) in nodes.iter().enumerate().skip(i) {
                let end = node.start + node.len;
                if end - first.start > self.max_len {
                    break;
                }
                text.push_str(&node.phrase);
                let span = &readings[first.start..end];
                let default = self.walk(span, &[], &Preferred::new());
                out.push(Pick {
                    key: span.join("-"),
                    text: text.clone(),
                    default: default.into_iter().map(|n| n.phrase).collect(),
                    explicit: i == j && node.explicit,
                });
            }
        }
        out
    }

    /// 游標處的候選：結束於游標的各長度詞（游標在最前面時改用從頭開始的詞），
    /// 長的在前，同長度依分數排序，只當候選的詞排在同讀音的一般詞之後。
    pub fn candidates(&self, readings: &[String], cursor: usize) -> Vec<Node> {
        let mut out = Vec::new();
        for len in (1..=self.max_len.min(readings.len())).rev() {
            let start = if cursor == 0 {
                0
            } else if len <= cursor {
                cursor - len
            } else {
                continue;
            };
            let span = &readings[start..start + len];
            let only = self.candidate_only.get(&span.join("-"));
            let phrases = self.phrases(span).iter().map(|(p, _)| p);
            for phrase in phrases.chain(only.into_iter().flatten()) {
                out.push(Node {
                    start,
                    len,
                    phrase: phrase.clone(),
                    explicit: true,
                });
            }
        }
        out
    }
}

/// 用各字的讀音（最常用的在前）組出詞的讀音；有字查不到時回傳空的。
fn derive_readings(word: &str, chars: &HashMap<char, Vec<String>>) -> Vec<String> {
    let Some(per_char) = word
        .chars()
        .map(|c| chars.get(&c))
        .collect::<Option<Vec<_>>>()
    else {
        return Vec::new();
    };
    let combos = per_char
        .iter()
        .try_fold(1usize, |n, r| n.checked_mul(r.len()));
    if combos.is_none_or(|n| n > MAX_DERIVED_READINGS) {
        let first: Vec<&str> = per_char.iter().map(|r| r[0].as_str()).collect();
        return vec![first.join("-")];
    }
    let mut out = vec![String::new()];
    for readings in per_char {
        out = out
            .iter()
            .flat_map(|prefix| {
                readings.iter().map(move |r| match prefix.is_empty() {
                    true => r.clone(),
                    false => format!("{prefix}-{r}"),
                })
            })
            .collect();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::words::{WordFilter, WordList};

    const FIXTURE: &str = "\
# 測試用小詞庫
_punctuation_list ， 0.0
ㄋㄧˇ 你 -3.0
ㄋㄧˇ 妳 -4.0
ㄏㄠˇ 好 -3.0
ㄋㄧˇ-ㄏㄠˇ 你好 -5.0
ㄋㄧˇ-ㄏㄠˇ 妳好 -6.0
ㄐㄧㄣ 今 -4.0
ㄐㄧㄣ MACRO@DATE_TODAY 0.0
";

    fn readings(s: &str) -> Vec<String> {
        s.split('-').map(String::from).collect()
    }

    fn text(nodes: &[Node]) -> String {
        nodes.iter().map(|n| n.phrase.as_str()).collect()
    }

    #[test]
    fn parse_skips_comments_controls_and_macros() {
        let d = Dictionary::parse(FIXTURE);
        assert!(d.has_reading("ㄋㄧˇ"));
        assert!(!d.has_reading("_punctuation_list"));
        assert_eq!(d.phrases(&readings("ㄐㄧㄣ")).len(), 1);
        assert_eq!(d.max_len, 2);
    }

    /// 不分聲調的拼寫和 `has_reading` 範圍相同：使用者詞算，只當候選的與多音節的不算。
    #[test]
    fn spellings_ignore_tones_and_follow_has_reading() {
        let mut d = Dictionary::parse("ㄋㄧˇ 你 -3.0\nㄐㄧㄣ 今 -4.0\nㄏㄠˇ-ㄉㄜ˙ 好的 -4.0\n");
        for spelling in ["ㄋㄧ", "ㄐㄧㄣ"] {
            assert!(d.has_spelling(spelling), "{spelling}");
        }
        for spelling in ["ㄋㄧˇ", "ㄏㄠ", "ㄉㄜ", "ㄏㄠˇ-ㄉㄜ"] {
            assert!(!d.has_spelling(spelling), "{spelling}");
        }
        d.add_words(&words("誒 ㄟˋ\n"), USER_WORD_SCORE);
        assert!(d.has_reading("ㄟˋ") && d.has_spelling("ㄟ"));
        d.add_candidate_words(&words("喔 ㄛˊ\n"));
        assert!(d.candidate_only.contains_key("ㄛˊ"));
        assert!(!d.has_reading("ㄛˊ") && !d.has_spelling("ㄛ"));
    }

    #[test]
    fn walk_prefers_best_total_score() {
        let d = Dictionary::parse(FIXTURE);
        // 你好 (-5) 勝過 你 + 好 (-6)。
        assert_eq!(
            text(&d.walk(&readings("ㄋㄧˇ-ㄏㄠˇ"), &[], &Preferred::new())),
            "你好"
        );
    }

    #[test]
    fn walk_respects_pins() {
        let d = Dictionary::parse(FIXTURE);
        let pin = Node {
            start: 0,
            len: 1,
            phrase: "妳".into(),
            explicit: true,
        };
        assert_eq!(
            text(&d.walk(&readings("ㄋㄧˇ-ㄏㄠˇ"), &[pin], &Preferred::new())),
            "妳好"
        );
    }

    #[test]
    fn candidates_end_at_cursor_longest_first() {
        let d = Dictionary::parse(FIXTURE);
        let r = readings("ㄋㄧˇ-ㄏㄠˇ");
        let at_end: Vec<_> = d.candidates(&r, 2).into_iter().map(|n| n.phrase).collect();
        assert_eq!(at_end, ["你好", "妳好", "好"]);
        let at_start: Vec<_> = d.candidates(&r, 0).into_iter().map(|n| n.phrase).collect();
        assert_eq!(at_start, ["你好", "妳好", "你", "妳"]);
    }

    fn words(text: &str) -> WordList {
        WordList::parse(text, &WordFilter::default())
    }

    /// 台有 2 個讀音（ㄊㄞˊ 較常用），泥有 2 個。
    const TAI_NI: &str = "\
ㄊㄞˊ 台 -3.0
ㄊㄞ 台 -6.0
ㄊㄞˊ 抬 -4.0
ㄋㄧˊ 泥 -4.5
ㄋㄧˋ 泥 -6.0
ㄋㄧˇ 你 -3.0
";

    fn phrases_of(d: &Dictionary, r: &str) -> Vec<(String, f64)> {
        d.phrases(&readings(r)).to_vec()
    }

    #[test]
    fn add_words_lists_all_reading_combinations() {
        let mut d = Dictionary::parse(TAI_NI);
        d.add_words(&words("台泥\n"), USER_WORD_SCORE);
        for r in ["ㄊㄞˊ-ㄋㄧˊ", "ㄊㄞˊ-ㄋㄧˋ", "ㄊㄞ-ㄋㄧˊ", "ㄊㄞ-ㄋㄧˋ"] {
            assert_eq!(
                phrases_of(&d, r),
                [("台泥".to_string(), USER_WORD_SCORE)],
                "{r}"
            );
        }
        // 打 ㄊㄞˊ-ㄋㄧˊ 有「台泥」候選，組句也選它。
        let r = readings("ㄊㄞˊ-ㄋㄧˊ");
        assert_eq!(d.candidates(&r, 2)[0].phrase, "台泥");
        assert_eq!(text(&d.walk(&r, &[], &Preferred::new())), "台泥");
    }

    #[test]
    fn add_words_uses_reading_override() {
        let mut d = Dictionary::parse(TAI_NI);
        d.add_words(&words("台泥 ㄊㄞˊ-ㄋㄧˊ\n"), USER_WORD_SCORE);
        assert_eq!(phrases_of(&d, "ㄊㄞˊ-ㄋㄧˊ").len(), 1);
        assert!(phrases_of(&d, "ㄊㄞ-ㄋㄧˋ").is_empty());
    }

    #[test]
    fn add_words_takes_most_common_reading_over_limit() {
        // 5 個字各 2 個讀音 = 32 組，超過上限，只取每字最常用的讀音。
        let mut d = Dictionary::parse(TAI_NI);
        d.add_words(&words("台泥台泥台\n"), USER_WORD_SCORE);
        let all: Vec<_> = d
            .entries
            .iter()
            .filter(|(_, l)| l.iter().any(|(p, _)| p == "台泥台泥台"))
            .collect();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0, "ㄊㄞˊ-ㄋㄧˊ-ㄊㄞˊ-ㄋㄧˊ-ㄊㄞˊ");
        assert_eq!(d.max_len, 5);
    }

    #[test]
    fn add_words_keeps_unreadable_words_for_correction_only() {
        let mut d = Dictionary::parse(TAI_NI);
        d.add_words(&words("台G\n"), USER_WORD_SCORE);
        assert!(
            d.entries
                .values()
                .all(|l| l.iter().all(|(p, _)| p != "台G"))
        );
        assert_eq!(d.max_len, 1, "打不出來的詞不改 lattice 長度");
        assert!(
            d.scored_words()
                .any(|(w, s)| w == "台G" && s == USER_WORD_SCORE)
        );
    }

    #[test]
    fn add_words_does_not_override_existing_score() {
        let mut d = Dictionary::parse(&format!("{TAI_NI}ㄊㄞˊ-ㄋㄧˊ 台泥 -5.5\n"));
        d.add_words(&words("台泥\n"), USER_WORD_SCORE);
        d.add_candidate_words(&words("台泥\n"));
        assert_eq!(phrases_of(&d, "ㄊㄞˊ-ㄋㄧˊ"), [("台泥".to_string(), -5.5)]);
        // 其他讀音原本沒有，照加；之後加的內建詞不覆蓋使用者詞，也不重複出現在候選。
        assert_eq!(
            phrases_of(&d, "ㄊㄞ-ㄋㄧˋ"),
            [("台泥".to_string(), USER_WORD_SCORE)]
        );
        assert!(d.candidate_only.is_empty());
    }

    #[test]
    fn add_words_keeps_lists_sorted() {
        let mut d = Dictionary::parse(&format!(
            "{TAI_NI}ㄊㄞˊ-ㄋㄧˊ 抬泥 -5.0\nㄊㄞˊ-ㄋㄧˊ 抬你 -7.0\n"
        ));
        d.add_words(&words("台泥\n"), -6.0);
        let order: Vec<String> = phrases_of(&d, "ㄊㄞˊ-ㄋㄧˊ")
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        assert_eq!(order, ["抬泥", "台泥", "抬你"]);
    }

    #[test]
    fn candidate_words_are_listed_but_not_composed() {
        // 九 + 元（-5.5）勝過內建詞「久元」；只當候選的詞不參與組句。
        let mut d = Dictionary::parse(
            "ㄐㄧㄡˇ 九 -3.0\nㄐㄧㄡˇ 久 -3.5\nㄩㄢˊ 元 -2.5\nㄐㄧㄡˇ-ㄩㄢˊ 九元 -7.0\n",
        );
        d.add_candidate_words(&words("久元\n"));
        let r = readings("ㄐㄧㄡˇ-ㄩㄢˊ");
        assert_eq!(text(&d.walk(&r, &[], &Preferred::new())), "九元");
        // 候選排在同讀音的一般詞之後。
        let at_end: Vec<_> = d.candidates(&r, 2).into_iter().map(|n| n.phrase).collect();
        assert_eq!(at_end, ["九元", "久元", "元"]);
        // 不當錯字修正的同音、近音候選（那些取自 phrases），但錯字修正認得它。
        assert!(d.phrases(&r).iter().all(|(p, _)| p != "久元"));
        assert!(d.scored_words().any(|(w, _)| w == "久元"));
        // 選了之後照 pin 固定。
        let pin = d
            .candidates(&r, 2)
            .into_iter()
            .find(|n| n.phrase == "久元")
            .unwrap();
        assert_eq!(text(&d.walk(&r, &[pin], &Preferred::new())), "久元");
    }

    #[test]
    fn candidate_words_offer_tai_ni() {
        let mut d = Dictionary::parse(TAI_NI);
        d.add_candidate_words(&words("台泥\n"));
        let r = readings("ㄊㄞˊ-ㄋㄧˊ");
        assert_eq!(d.candidates(&r, 2)[0].phrase, "台泥");
        // 組句仍是兩個單字，不是詞。
        assert_eq!(d.walk(&r, &[], &Preferred::new()).len(), 2);
    }

    fn learned(pairs: &[(&str, &str)]) -> Preferred {
        let pairs = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
        pairs.collect()
    }

    /// 拆成單字分數較高（−4.4，比使用者詞的 −4.5 還高）的詞，以及包含較短常選詞的詞，學會後都組得出來。
    #[test]
    fn preferred_word_beats_its_own_split() {
        let d = Dictionary::parse(
            "ㄌㄧㄠˇ 了 -2.6\nㄉㄜ˙ 的 -1.8\nㄌㄧㄠˇ-ㄉㄜ˙ 了得 -5.7\n\
             ㄌㄧㄠˇ-ㄉㄜ˙-ㄉㄜ˙ 了得得 -9.0\n",
        );
        let short = ("ㄌㄧㄠˇ-ㄉㄜ˙", "了得");
        let long = ("ㄌㄧㄠˇ-ㄉㄜ˙-ㄉㄜ˙", "了得得");
        let r = readings(long.0);
        assert_eq!(text(&d.walk(&r[..2], &[], &Preferred::new())), "了的");
        assert_eq!(text(&d.walk(&r[..2], &[], &learned(&[short]))), "了得");
        assert_eq!(text(&d.walk(&r, &[], &learned(&[short]))), "了得的");
        assert_eq!(text(&d.walk(&r, &[], &learned(&[short, long]))), "了得得");
    }

    /// 學會的詞不搶鄰近的字。
    #[test]
    fn preferred_word_keeps_neighboring_segmentation() {
        let d = Dictionary::parse(
            "ㄉㄜ˙ 的 -1.8\nㄏㄨㄚˋ 化 -3.2\nㄗㄨㄛˋ 作 -2.9\nㄉㄜ˙-ㄏㄨㄚˋ 的話 -3.4\n\
             ㄏㄨㄚˋ-ㄗㄨㄛˋ 畫作 -4.8\nㄏㄨㄚˋ-ㄗㄨㄛˋ 化作 -5.6\n",
        );
        let p = learned(&[("ㄏㄨㄚˋ-ㄗㄨㄛˋ", "化作")]);
        let r = readings("ㄉㄜ˙-ㄏㄨㄚˋ-ㄗㄨㄛˋ");
        assert_eq!(text(&d.walk(&r[1..], &[], &p)), "化作");
        assert_eq!(text(&d.walk(&r, &[], &p)), "的話作");
    }

    /// 常選的詞已從詞語檔刪掉（不在候選中）時忽略，單音節、多音節都一樣。
    #[test]
    fn preferred_words_no_longer_listed_are_ignored() {
        let p = learned(&[("ㄊㄞˊ-ㄋㄧˊ", "台泥"), ("ㄋㄧˊ", "尼")]);
        let r = readings("ㄊㄞˊ-ㄋㄧˊ");
        let mut d = Dictionary::parse(&format!("{TAI_NI}ㄊㄞˊ-ㄋㄧˊ 抬泥 -9.0\n"));
        assert_eq!(d.walk(&r, &[], &p), d.walk(&r, &[], &Preferred::new()));
        d.add_candidate_words(&words("台泥\n"));
        assert_eq!(d.walk(&r, &[], &p).len(), 1);
        assert_eq!(text(&d.walk(&r, &[], &p)), "台泥");
    }
}
