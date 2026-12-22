//! 詞語檔：隨 app 附的內建詞語（公司簡稱、台灣用語）與使用者自己的詞語檔。
//!
//! 檔案格式（UTF-8）：一行一個詞，`#` 開頭是註解，空行略過。詞後面可以空白接讀音覆蓋，格式同
//! 注音詞庫，音節以 `-` 連接，例：`台泥 ㄊㄞˊ-ㄋㄧˊ`；第二欄不是注音（例如詞頻）時忽略。
//! 沒寫讀音的詞由詞庫的單字讀音推導（見 [`crate::engine::bopomofo::Dictionary::add_words`]）。
//! 使用者詞參與注音組句；內建詞只當候選（[`crate::engine::bopomofo::Dictionary::add_candidate_words`]）。
//!
//! 防止大陸用語與簡體字混進來：[`WordFilter`] 收拒收清單（大陸用語）與簡體專用字，
//! 內建與使用者的詞都要過濾，略過的詞記下原因給設定視窗顯示。
//!
//! 詞語的用途：注音候選與錯字修正（加進注音詞庫），以及建議預測（[`WordIndex`]）。

use std::collections::{BTreeMap, HashSet};
use std::ops::Bound;
use std::path::Path;
use std::{fmt, fs, io};

/// 內建詞語檔（在詞語目錄下），依序合併成一份。
pub const BUILTIN_FILES: [&str; 2] = ["tw-companies.txt", "tw-phrases.txt"];
/// 拒收清單：大陸用語，一行一詞。
pub const MAINLAND_FILE: &str = "mainland-terms.txt";
/// 簡體專用字，一行一字。
pub const SIMPLIFIED_FILE: &str = "simplified-chars.txt";

/// 詞的來源。雲端 profile 只能送內建詞（公開資料），使用者詞要另外同意。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Builtin,
    User,
}

/// 詞被略過的原因。
#[derive(Debug, Clone, PartialEq)]
pub enum Skip {
    /// 在大陸用語拒收清單中。
    Mainland,
    /// 含簡體專用字。
    Simplified(char),
    /// 讀音覆蓋的音節數和字數不同。
    BadReading,
}

impl fmt::Display for Skip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Skip::Mainland => write!(f, "大陸用語"),
            Skip::Simplified(c) => write!(f, "含簡體字「{c}」"),
            Skip::BadReading => write!(f, "讀音和字數不符"),
        }
    }
}

/// 拒收清單與簡體專用字。
#[derive(Debug, Default)]
pub struct WordFilter {
    mainland: HashSet<String>,
    simplified: HashSet<char>,
}

impl WordFilter {
    /// `mainland` 一行一詞，`simplified` 一行一字（取每行第一個字）。
    pub fn parse(mainland: &str, simplified: &str) -> Self {
        Self {
            mainland: lines(mainland).map(str::to_string).collect(),
            simplified: lines(simplified).filter_map(|l| l.chars().next()).collect(),
        }
    }

    /// 讀詞語目錄下的 [`MAINLAND_FILE`] 與 [`SIMPLIFIED_FILE`]；檔案不存在時當空的。
    pub fn load(dir: &Path) -> io::Result<Self> {
        Ok(Self::parse(
            &read_optional(&dir.join(MAINLAND_FILE))?,
            &read_optional(&dir.join(SIMPLIFIED_FILE))?,
        ))
    }

    /// 收下回傳 `Ok`，否則回傳略過的原因。
    pub fn check(&self, word: &str) -> Result<(), Skip> {
        if self.mainland.contains(word) {
            return Err(Skip::Mainland);
        }
        match word.chars().find(|c| self.simplified.contains(c)) {
            Some(c) => Err(Skip::Simplified(c)),
            None => Ok(()),
        }
    }
}

/// 一個詞與它的讀音覆蓋（`-` 連接的音節）。
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub reading: Option<String>,
}

/// 一份詞語檔解析後的結果：收下的詞（去重，保留第一次出現的）與略過的詞。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WordList {
    pub words: Vec<Word>,
    pub skipped: Vec<(String, Skip)>,
}

impl WordList {
    pub fn parse(text: &str, filter: &WordFilter) -> Self {
        let mut list = Self::default();
        let mut seen = HashSet::new();
        for line in lines(text) {
            let mut fields = line.split_whitespace();
            let Some(word) = fields.next() else {
                continue;
            };
            let reading = fields.next().filter(|r| is_bopomofo(r));
            if !seen.insert(word) {
                continue;
            }
            let check = match reading {
                Some(r) if r.split('-').count() != word.chars().count() => Err(Skip::BadReading),
                _ => filter.check(word),
            };
            match check {
                Ok(()) => list.words.push(Word {
                    text: word.to_string(),
                    reading: reading.map(str::to_string),
                }),
                Err(skip) => list.skipped.push((word.to_string(), skip)),
            }
        }
        list
    }

    /// 讀詞語檔；檔案不存在時當空的。
    pub fn load(path: &Path, filter: &WordFilter) -> io::Result<Self> {
        Ok(Self::parse(&read_optional(path)?, filter))
    }

    /// 讀詞語目錄下的 [`BUILTIN_FILES`]，合併成一份（跨檔去重）；檔案不存在時當空的。
    pub fn load_builtin(dir: &Path, filter: &WordFilter) -> io::Result<Self> {
        let mut text = String::new();
        for file in BUILTIN_FILES {
            text.push_str(&read_optional(&dir.join(file))?);
            text.push('\n');
        }
        Ok(Self::parse(&text, filter))
    }
}

/// 給建議預測用的詞語索引（只收詞語檔的詞，不含注音詞庫）。
#[derive(Debug, Default, PartialEq)]
pub struct WordIndex {
    words: BTreeMap<String, Source>,
    /// 最長詞的字數。
    max_len: usize,
}

impl WordIndex {
    /// 同一個詞在內建與使用者詞語都有時算內建（公開資料，雲端也能送）。
    pub fn new(builtin: &WordList, user: &WordList) -> Self {
        let mut index = Self::default();
        for (list, source) in [(builtin, Source::Builtin), (user, Source::User)] {
            for word in &list.words {
                index.max_len = index.max_len.max(word.text.chars().count());
                index.words.entry(word.text.clone()).or_insert(source);
            }
        }
        index
    }

    /// 已輸入文字結尾 2 字以上是某個詞的開頭時，回傳該詞剩下的部分與來源。
    /// 結尾對上越多字的排越前面，同樣字數依詞的字典序；剩下部分相同的只留一個。
    pub fn completions(&self, typed: &str) -> Vec<(&str, Source)> {
        let starts: Vec<usize> = typed.char_indices().map(|(i, _)| i).collect();
        let mut out: Vec<(&str, Source)> = Vec::new();
        for k in (2..=starts.len().min(self.max_len.saturating_sub(1))).rev() {
            let tail = &typed[starts[starts.len() - k]..];
            for (word, source) in self
                .words
                .range::<str, _>((Bound::Included(tail), Bound::Unbounded))
            {
                let Some(rest) = word.strip_prefix(tail) else {
                    break;
                };
                if !rest.is_empty() && !out.iter().any(|(r, _)| *r == rest) {
                    out.push((rest, *source));
                }
            }
        }
        out
    }

    /// `text` 中出現的已知詞（2 字以上）與來源，依出現順序，重複的只留一個。
    pub fn contains_in(&self, text: &str) -> Vec<(&str, Source)> {
        let chars: Vec<char> = text.chars().collect();
        let mut out: Vec<(&str, Source)> = Vec::new();
        for start in 0..chars.len() {
            for len in 2..=self.max_len.min(chars.len() - start) {
                let piece: String = chars[start..start + len].iter().collect();
                if let Some((word, source)) = self.words.get_key_value(&piece)
                    && !out.iter().any(|(w, _)| w == word)
                {
                    out.push((word, *source));
                }
            }
        }
        out
    }
}

/// 有內容的行：去掉 BOM 與前後空白，略過空行與 `#` 註解。
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
}

/// 是否是注音讀音：注音符號、聲調與 `-`。
fn is_bopomofo(s: &str) -> bool {
    s.chars()
        .all(|c| matches!(c, '\u{3105}'..='\u{3129}' | 'ˊ' | 'ˇ' | 'ˋ' | '˙' | '-'))
}

/// 讀文字檔；不存在時回傳空字串。
pub fn read_optional(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter() -> WordFilter {
        WordFilter::parse("# 大陸用語\n短信\n", "软\n件\n")
    }

    fn texts(list: &WordList) -> Vec<&str> {
        list.words.iter().map(|w| w.text.as_str()).collect()
    }

    #[test]
    fn parse_skips_comments_blank_lines_and_duplicates() {
        let list = WordList::parse("\u{feff}# 註解\n\n台泥\n  亞泥  \n台泥\n", &filter());
        assert_eq!(texts(&list), ["台泥", "亞泥"]);
        assert!(list.skipped.is_empty());
    }

    #[test]
    fn parse_reads_reading_override() {
        let list = WordList::parse("台泥 ㄊㄞˊ-ㄋㄧˊ\n台積電 100\n", &filter());
        assert_eq!(list.words[0].reading.as_deref(), Some("ㄊㄞˊ-ㄋㄧˊ"));
        // 第二欄不是注音（詞頻等）就忽略。
        assert_eq!(list.words[1].reading, None);
    }

    #[test]
    fn parse_skips_mainland_simplified_and_bad_readings() {
        let list = WordList::parse("短信\n软体\n台泥 ㄊㄞˊ\n隨身碟\n", &filter());
        assert_eq!(texts(&list), ["隨身碟"]);
        assert_eq!(
            list.skipped,
            [
                ("短信".to_string(), Skip::Mainland),
                ("软体".to_string(), Skip::Simplified('软')),
                ("台泥".to_string(), Skip::BadReading),
            ]
        );
        assert_eq!(list.skipped[1].1.to_string(), "含簡體字「软」");
    }

    #[test]
    fn load_treats_missing_files_as_empty() {
        let dir = Path::new("/nonexistent/hiime/words");
        let filter = WordFilter::load(dir).unwrap();
        assert!(filter.check("短信").is_ok());
        assert_eq!(
            WordList::load_builtin(dir, &filter).unwrap(),
            WordList::default()
        );
    }

    #[test]
    fn load_builtin_merges_files() {
        let dir = std::env::temp_dir().join(format!("hiime-words-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(BUILTIN_FILES[0]), "台泥\n亞泥").unwrap();
        fs::write(dir.join(BUILTIN_FILES[1]), "隨身碟\n台泥\n短信\n").unwrap();
        fs::write(dir.join(MAINLAND_FILE), "短信\n").unwrap();
        let filter = WordFilter::load(&dir).unwrap();
        let list = WordList::load_builtin(&dir, &filter).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(texts(&list), ["台泥", "亞泥", "隨身碟"]);
        assert_eq!(list.skipped.len(), 1);
    }

    fn index() -> WordIndex {
        let builtin = WordList::parse("台積電\n台泥\n台泥公司\n", &filter());
        let user = WordList::parse("台泥\n我的詞語\n", &filter());
        WordIndex::new(&builtin, &user)
    }

    #[test]
    fn completions_need_two_chars_and_longer_word() {
        let i = index();
        assert_eq!(i.completions("我想買台積"), [("電", Source::Builtin)]);
        assert_eq!(i.completions("我的詞"), [("語", Source::User)]);
        assert!(i.completions("台").is_empty(), "只有 1 字");
        assert!(i.completions("台積電").is_empty(), "已經打完");
        assert!(i.completions("").is_empty());
    }

    #[test]
    fn completions_prefer_longer_tail() {
        // 「台泥公」對上 3 字排前面，「泥公」不是任何詞的開頭。
        let builtin = WordList::parse("台泥公司\n公司法\n", &filter());
        let i = WordIndex::new(&builtin, &WordList::default());
        assert_eq!(i.completions("台泥公"), [("司", Source::Builtin)]);
        assert_eq!(i.completions("的公司"), [("法", Source::Builtin)]);
    }

    #[test]
    fn contains_in_lists_known_words_in_order() {
        let i = index();
        assert_eq!(
            i.contains_in("台泥公司和我的詞語，還有台泥"),
            [
                ("台泥", Source::Builtin),
                ("台泥公司", Source::Builtin),
                ("我的詞語", Source::User),
            ]
        );
        assert!(i.contains_in("台").is_empty());
    }
}
