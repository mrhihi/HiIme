//! 注音詞庫與組句（讀音 lattice 上的 Viterbi）。
//!
//! 詞庫檔格式（與 McBopomofo 建好的 `data.txt` 相同）：每行 `讀音 詞 分數`，以空白分隔。
//! - 讀音為注音音節，多音節以 `-` 連接，例：`ㄋㄧˇ-ㄏㄠˇ 你好 -5.08871408`。
//! - 分數是 log10 機率（unigram），越大越常用。
//! - `#` 開頭為註解；讀音以 `_` 開頭（標點等控制項）與 `MACRO@` 詞（日期巨集）略過。

use std::collections::HashMap;
use std::path::Path;
use std::{fs, io};

/// 詞庫裡找不到單一音節時的保底分數（正常輸入不會發生，見 [`Dictionary::walk`]）。
const MISSING_SCORE: f64 = -99.0;

/// 讀音序列上的一段：從第 `start` 個音節起、共 `len` 個音節，對應到 `phrase`。
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub start: usize,
    pub len: usize,
    pub phrase: String,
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
    /// 詞庫中最長詞的音節數，限制 lattice 的邊長。
    max_len: usize,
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

    /// 這個單一音節讀音是否在詞庫中。
    pub fn has_reading(&self, reading: &str) -> bool {
        self.entries.contains_key(reading)
    }

    /// 所有詞與分數（不含讀音），同一個詞可能因多種讀音出現多次。
    pub fn scored_words(&self) -> impl Iterator<Item = (&str, f64)> {
        self.entries
            .values()
            .flat_map(|list| list.iter().map(|(phrase, score)| (phrase.as_str(), *score)))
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
    pub fn walk(&self, readings: &[String], pins: &[Node]) -> Vec<Node> {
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
                        Some((pin.phrase.clone(), 0.0))
                    }
                    Some(_) => None,
                    None => match self.phrases(&readings[start..end]).first() {
                        Some((phrase, score)) => Some((phrase.clone(), *score)),
                        None if len == 1 => Some((readings[start].clone(), MISSING_SCORE)),
                        None => None,
                    },
                };
                let Some((phrase, score)) = edge else {
                    continue;
                };
                let total = scores[start] + score;
                if total > scores[end] {
                    scores[end] = total;
                    best[end] = Some(Node { start, len, phrase });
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
        nodes
    }

    /// 游標處的候選：結束於游標的各長度詞（游標在最前面時改用從頭開始的詞），
    /// 長的在前，同長度依分數排序。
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
            for (phrase, _) in self.phrases(&readings[start..start + len]) {
                out.push(Node {
                    start,
                    len,
                    phrase: phrase.clone(),
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn walk_prefers_best_total_score() {
        let d = Dictionary::parse(FIXTURE);
        // 你好 (-5) 勝過 你 + 好 (-6)。
        assert_eq!(text(&d.walk(&readings("ㄋㄧˇ-ㄏㄠˇ"), &[])), "你好");
    }

    #[test]
    fn walk_respects_pins() {
        let d = Dictionary::parse(FIXTURE);
        let pin = Node {
            start: 0,
            len: 1,
            phrase: "妳".into(),
        };
        assert_eq!(text(&d.walk(&readings("ㄋㄧˇ-ㄏㄠˇ"), &[pin])), "妳好");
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
}
