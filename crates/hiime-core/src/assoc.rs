//! 關聯字詞索引：從注音詞庫（含詞語檔的詞）找出可以接在已輸入文字後面的詞。
//!
//! 比對規則（[`AssocIndex::completions`]）：
//! - 先把已輸入文字的結尾切成詞（[`best_segmentation`]），只從詞的邊界開始比對：「開會」是一個詞，
//!   不會拿「會」去配「會議」。從邊界到結尾可以跨好幾個詞（「台｜積」配到「台積電」）。
//! - 只有單獨一個字時，略過虛字（[`COMMON_CHARS`]），而且詞的分數要達到 [`MIN_CHAR_WORD_SCORE`]，
//!   擋掉人名等冷門的詞。
//! - 補上的部分全是虛字，或只是兩個詞剛好常接在一起（黏合度不到 [`MIN_COHESION`]，
//!   例如「會出」「今天會」）的不算。
//! - 從對上最多字的邊界取，有找到就不再看較短的（「台｜積」有「台積電」就不列「積極」）。依分數排序，
//!   互為開頭的只留排在前面的（有「北市」就不列「北市長」）。
//!
//! 每次文字改變時在按鍵路徑上同步執行：詞依字典序排好，用二分搜尋找前綴的範圍。

use std::collections::HashMap;

use crate::correct::best_segmentation;
use crate::engine::bopomofo::Dictionary;

/// 常見虛字：單獨一個時後面什麼都能接，補上去也沒有幫助。
const COMMON_CHARS: &str = "的了是我你他她們在有就也和不這那一個";
/// 斷詞時看結尾幾個字。
pub(crate) const TAIL_CHARS: usize = 12;
/// 由單獨一個字補成的詞，分數（log10 機率）至少要多少。
const MIN_CHAR_WORD_SCORE: f64 = -4.7;
/// 由兩個字以上補成的詞，分數至少要多少。
const MIN_WORD_SCORE: f64 = -6.3;
/// 詞的分數至少要比「已輸入部分」與「補上部分」各自的分數相加高出多少，才算一個詞，而不是常見的連用。
const MIN_COHESION: f64 = 1.2;

/// 依字典序排列的（詞, 分數），同一個詞取各讀音中最高的分數。
#[derive(Debug, Default)]
pub struct AssocIndex(Vec<(String, f64)>);

impl AssocIndex {
    pub fn from_dictionary(dict: &Dictionary) -> Self {
        let mut best: HashMap<&str, f64> = HashMap::new();
        for (word, score) in dict.scored_words() {
            best.entry(word)
                .and_modify(|s| *s = s.max(score))
                .or_insert(score);
        }
        let mut words: Vec<(String, f64)> =
            best.into_iter().map(|(w, s)| (w.to_string(), s)).collect();
        words.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Self(words)
    }

    fn score(&self, word: &str) -> Option<f64> {
        let i = self
            .0
            .binary_search_by(|(w, _)| w.as_str().cmp(word))
            .ok()?;
        Some(self.0[i].1)
    }

    pub fn contains(&self, word: &str) -> bool {
        self.score(word).is_some()
    }

    /// 結尾 [`TAIL_CHARS`] 個字中，每個詞開頭的位元組位置。
    fn boundaries(&self, typed: &str) -> Vec<usize> {
        let at: Vec<(usize, char)> = typed.char_indices().collect();
        let at = &at[at.len().saturating_sub(TAIL_CHARS)..];
        let chars: Vec<char> = at.iter().map(|(_, c)| *c).collect();
        let (_, word_len) = best_segmentation(&chars, &|w| self.score(w));
        let mut out = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            out.push(at[i].0);
            i += word_len[i];
        }
        out
    }

    /// 已輸入文字的最後一個詞；是單獨的虛字或不認得的字時是空的。
    pub fn last_word<'a>(&self, typed: &'a str) -> &'a str {
        let word = self.boundaries(typed).last().map_or("", |&i| &typed[i..]);
        if is_common(word) || !self.contains(word) {
            return "";
        }
        word
    }

    /// `text` 開頭的第一個詞。
    pub fn first_word<'a>(&self, text: &'a str) -> &'a str {
        let chars: Vec<char> = text.chars().take(TAIL_CHARS).collect();
        let (_, word_len) = best_segmentation(&chars, &|w| self.score(w));
        let bytes = chars
            .iter()
            .take(word_len.first().copied().unwrap_or(0))
            .map(|c| c.len_utf8())
            .sum();
        &text[..bytes]
    }

    /// 可以接在 `typed` 後面的詞，最多 `max` 個，依模組說明的規則排序：
    /// （已輸入的部分, 要補上的部分），兩者接起來是一個詞。
    pub fn completions<'a>(&'a self, typed: &'a str, max: usize) -> Vec<(&'a str, &'a str)> {
        let mut out: Vec<(&str, &str)> = Vec::new();
        for start in self.boundaries(typed) {
            let head = &typed[start..];
            let single = head.chars().nth(1).is_none();
            if single && is_common(head) {
                continue;
            }
            let min = if single {
                MIN_CHAR_WORD_SCORE
            } else {
                MIN_WORD_SCORE
            };
            let head_score = self.score(head);
            let from = self.0.partition_point(|(w, _)| w.as_str() < head);
            let mut found: Vec<(&str, f64)> = self.0[from..]
                .iter()
                .map_while(|(w, s)| Some((w.strip_prefix(head)?, *s)))
                .filter(|(rest, s)| *s >= min && !is_common(rest))
                .filter(|(rest, s)| match (head_score, self.score(rest)) {
                    (Some(a), Some(b)) => s - a - b >= MIN_COHESION,
                    _ => true,
                })
                .collect();
            found.sort_by(|a, b| b.1.total_cmp(&a.1));
            for (rest, _) in found {
                if out.len() == max {
                    break;
                }
                if !out
                    .iter()
                    .any(|(_, o)| o.starts_with(rest) || rest.starts_with(o))
                {
                    out.push((head, rest));
                }
            }
            if !out.is_empty() {
                break;
            }
        }
        out
    }
}

/// 是空的，或全部是虛字。
pub(crate) fn is_common(text: &str) -> bool {
    text.chars().all(|c| COMMON_CHARS.contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::bopomofo::USER_WORD_SCORE;
    use crate::words::{WordFilter, WordList};

    /// 分數取自實際詞庫。
    const WORDS: &str = "\
ㄅ 會 -2.62
ㄅ 議 -3.44
ㄅ 的 -1.81
ㄅ 出 -2.83
ㄅ 員 -3.12
ㄅ 開 -3.06
ㄅ 室 -3.64
ㄅ 今天 -3.19
ㄅ 下午 -3.93
ㄅ 會議 -3.69
ㄅ 會的 -3.91
ㄅ 會出 -4.40
ㄅ 會員 -4.30
ㄅ 會稽 -5.80
ㄅ 開會 -4.48
ㄅ 開會時間 -6.01
ㄅ 會議室 -4.73
ㄅ 會議記錄 -5.27
ㄅ 會議記錄簿 -6.00
ㄅ 今天的 -3.96
ㄅ 今天會 -5.29
ㄅ 的話 -3.42
ㄅ 下午茶 -5.01
ㄅ 天下 -4.19
ㄅ 天下為公 -5.00
ㄅ 天 -3.12
ㄅ 下 -2.83
ㄅ 台 -2.87
ㄅ 積 -3.80
ㄅ 積極 -4.20
ㄅ 泥 -4.55
";

    fn index() -> AssocIndex {
        let mut dict = Dictionary::parse(WORDS);
        let list = |t: &str| WordList::parse(t, &WordFilter::default());
        dict.add_words(&list("台G\n"), USER_WORD_SCORE);
        dict.add_candidate_words(&list("台積電\n"));
        AssocIndex::from_dictionary(&dict)
    }

    fn rests<'a>(i: &'a AssocIndex, typed: &'a str) -> Vec<&'a str> {
        i.completions(typed, 9)
            .into_iter()
            .map(|(_, r)| r)
            .collect()
    }

    #[test]
    fn completes_last_word_by_score() {
        let i = index();
        assert_eq!(
            i.completions("今天下午的會議", 9),
            [("會議", "室"), ("會議", "記錄")],
            "「記錄簿」和「記錄」互為開頭，只留分數高的"
        );
        assert_eq!(i.completions("會議", 1), [("會議", "室")]);
        assert_eq!(rests(&i, "下午"), ["茶"]);
        assert!(rests(&i, "").is_empty());
    }

    #[test]
    fn matches_only_from_word_boundaries() {
        let i = index();
        assert_eq!(rests(&i, "開會"), ["時間"], "「開會」不可配到「會議」");
        // 「今天｜下」：「天下」不從邊界開始。
        assert!(!rests(&i, "今天下").contains(&"為公"));
        // 跨兩個詞的結尾剛好是詞的開頭。
        assert_eq!(i.completions("我想買台積", 9), [("台積", "電")]);
    }

    #[test]
    fn single_char_skips_function_words_rare_words_and_fragments() {
        let i = index();
        assert!(rests(&i, "今天下午的").is_empty(), "虛字不補「的話」");
        // 「會的」「會出」是片段，「會稽」太冷門。
        assert_eq!(rests(&i, "會"), ["議", "員"]);
        assert!(rests(&i, "今天").is_empty(), "「今天的」「今天會」是片段");
    }

    #[test]
    fn includes_user_and_candidate_only_words() {
        let i = index();
        assert!(i.contains("台G") && i.contains("台積電"));
        assert_eq!(rests(&i, "台"), ["G"]);
    }

    #[test]
    fn first_and_last_word() {
        let i = index();
        assert_eq!(i.first_word("會議室在三樓"), "會議室");
        assert_eq!(i.first_word(""), "");
        assert_eq!(i.last_word("今天下午開會"), "開會");
        assert_eq!(i.last_word("今天下午的"), "", "虛字不算");
        assert_eq!(i.last_word("今天下午，"), "", "不認得的字不算");
    }
}
