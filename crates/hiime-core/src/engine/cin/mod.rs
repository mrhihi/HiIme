//! `.cin` 字根表輸入引擎（相容 gcin／OpenVanilla 的 .cin 格式）。
//!
//! 支援的指令：`%gen_inp`（接受但不使用）、`%ename`、`%cname`、`%selkey`、
//! `%keyname begin/end`（字根鍵與顯示名稱）、`%chardef begin/end`（碼 → 字，同碼多字依檔案順序）。
//! `#` 開頭為註解，其他 `%` 指令略過。
//!
//! 按鍵規則（沒在組字時，引擎不處理的按鍵原樣交給 App）：
//! - 字根鍵：加入編碼，超過表中最長碼長的按鍵忽略。候選隨打隨查，非空即顯示（全部給外殼，翻頁由外殼負責）。
//! - 萬用字元 `*`：比對任意長度（含零個）的字根，只在已有編碼時才算輸入（沒在組字時交給 App，
//!   避免列出整張表）；表中若把 `*` 定義成字根鍵，就當一般字根。
//! - 候選顯示中按 `%selkey` 的鍵：選第幾個候選並送出；`Key::Select` 可選任一個。
//!   字根鍵優先：選字鍵若同時是字根鍵，按下時一律加碼，這類表改用 Space 或 `Key::Select` 選字。
//! - Space：送出第一個候選；沒有候選時忽略。
//! - Enter：把已打的鍵原樣送出（例如要打英文）。Backspace 刪最後一鍵，Esc 清除。
//! - Tab 一律不吃。

use std::collections::HashMap;
use std::path::Path;
use std::{fs, io};

use super::{Engine, EngineResponse, Key};

/// 萬用字元。
const WILDCARD: char = '*';

#[derive(Debug, Default)]
pub struct CinTable {
    pub ename: String,
    pub cname: String,
    pub selkey: Vec<char>,
    /// 字根鍵 → 顯示名稱。
    keynames: HashMap<char, String>,
    /// 依檔案順序的 (碼, 字)，供萬用字元查詢。
    chardef: Vec<(String, String)>,
    /// 碼 → 字（依檔案順序），供一般查詢。
    by_code: HashMap<String, Vec<String>>,
    max_code_len: usize,
}

impl CinTable {
    pub fn load(path: &Path) -> io::Result<Self> {
        Self::parse(&fs::read_to_string(path)?)
            .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        enum Section {
            None,
            KeyName,
            CharDef,
        }
        let mut table = Self::default();
        let mut section = Section::None;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (head, rest) = line
                .split_once(char::is_whitespace)
                .map_or((line, ""), |(h, r)| (h, r.trim()));
            match (head, rest) {
                ("%keyname", "begin") => section = Section::KeyName,
                ("%chardef", "begin") => section = Section::CharDef,
                ("%keyname" | "%chardef", "end") => section = Section::None,
                ("%ename", _) => table.ename = rest.to_string(),
                ("%cname", _) => table.cname = rest.to_string(),
                ("%selkey", _) => table.selkey = rest.chars().collect(),
                _ if head.starts_with('%') => {}
                _ => match section {
                    Section::None => {}
                    Section::KeyName => {
                        let mut chars = head.chars();
                        if let (Some(key), None) = (chars.next(), chars.next()) {
                            table.keynames.insert(key, rest.to_string());
                        }
                    }
                    Section::CharDef if !rest.is_empty() => {
                        table.max_code_len = table.max_code_len.max(head.chars().count());
                        table
                            .by_code
                            .entry(head.to_string())
                            .or_default()
                            .push(rest.to_string());
                        table.chardef.push((head.to_string(), rest.to_string()));
                    }
                    Section::CharDef => {}
                },
            }
        }
        if table.keynames.is_empty() || table.chardef.is_empty() {
            return Err("缺少 %keyname 或 %chardef 區段".into());
        }
        Ok(table)
    }

    fn is_key(&self, c: char) -> bool {
        self.keynames.contains_key(&c)
    }

    fn uses_wildcard(&self, code: &str) -> bool {
        !self.is_key(WILDCARD) && code.contains(WILDCARD)
    }

    /// `%chardef` 的條目數（同碼多字各算一筆）。
    pub fn entry_count(&self) -> usize {
        self.chardef.len()
    }

    /// 查碼。碼中含萬用字元時逐筆比對，否則直接查表。
    pub fn lookup(&self, code: &str) -> Vec<String> {
        if self.uses_wildcard(code) {
            let pattern: Vec<char> = code.chars().collect();
            self.chardef
                .iter()
                .filter(|(c, _)| glob(&pattern, &c.chars().collect::<Vec<_>>()))
                .map(|(_, v)| v.clone())
                .collect()
        } else {
            self.by_code.get(code).cloned().unwrap_or_default()
        }
    }
}

/// `*` 比對任意長度（含零個）字元的簡單萬用字元比對。
fn glob(pattern: &[char], text: &[char]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((&WILDCARD, rest)) => (0..=text.len()).any(|i| glob(rest, &text[i..])),
        Some((p, rest)) => text.first() == Some(p) && glob(rest, &text[1..]),
    }
}

pub struct CinEngine {
    table: CinTable,
    code: String,
    candidates: Vec<String>,
}

impl CinEngine {
    pub fn new(table: CinTable) -> Self {
        Self {
            table,
            code: String::new(),
            candidates: Vec::new(),
        }
    }

    fn set_code(&mut self, code: String) {
        self.candidates = if code.is_empty() {
            Vec::new()
        } else {
            self.table.lookup(&code)
        };
        self.code = code;
    }

    fn commit(&mut self, text: String) -> EngineResponse {
        self.set_code(String::new());
        EngineResponse {
            consumed: true,
            commit: text,
            ..Default::default()
        }
    }

    fn response(&self) -> EngineResponse {
        let preedit: String = self
            .code
            .chars()
            .map(|c| {
                self.table
                    .keynames
                    .get(&c)
                    .cloned()
                    .unwrap_or(c.to_string())
            })
            .collect();
        EngineResponse {
            consumed: true,
            cursor: preedit.chars().count(),
            preedit,
            commit: String::new(),
            candidates: self.candidates.clone(),
        }
    }
}

impl Engine for CinEngine {
    fn handle_key(&mut self, key: Key) -> EngineResponse {
        if key == Key::Tab || (self.code.is_empty() && !matches!(key, Key::Char(_))) {
            return EngineResponse::pass();
        }
        match key {
            Key::Select(i) => {
                if let Some(text) = self.candidates.get(i).cloned() {
                    return self.commit(text);
                }
            }
            Key::Char(c) => {
                if !self.table.is_key(c)
                    && let Some(i) = self.table.selkey.iter().position(|&k| k == c)
                    && let Some(text) = self.candidates.get(i).cloned()
                {
                    return self.commit(text);
                }
                let is_input = self.table.is_key(c) || (c == WILDCARD && !self.code.is_empty());
                if !is_input {
                    if self.code.is_empty() {
                        return EngineResponse::pass();
                    }
                } else if self.code.chars().count() < self.table.max_code_len {
                    let mut code = self.code.clone();
                    code.push(c);
                    self.set_code(code);
                }
            }
            Key::Space => {
                if let Some(first) = self.candidates.first().cloned() {
                    return self.commit(first);
                }
            }
            Key::Enter => {
                let raw = self.code.clone();
                return self.commit(raw);
            }
            Key::Backspace => {
                let mut code = self.code.clone();
                code.pop();
                self.set_code(code);
            }
            Key::Esc => self.set_code(String::new()),
            Key::Tab | Key::Left | Key::Right | Key::Up | Key::Down => {}
        }
        self.response()
    }

    fn reset(&mut self) {
        self.set_code(String::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toy() -> CinTable {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy.cin");
        CinTable::load(&path).expect("載入玩具表")
    }

    fn type_keys(e: &mut CinEngine, keys: &str) -> EngineResponse {
        let mut last = EngineResponse::pass();
        for c in keys.chars() {
            last = e.handle_key(if c == ' ' { Key::Space } else { Key::Char(c) });
        }
        last
    }

    #[test]
    fn parses_header_keynames_and_chardef() {
        let t = toy();
        assert_eq!(t.ename, "Toy");
        assert_eq!(t.cname, "玩具");
        assert_eq!(t.selkey, ['1', '2', '3']);
        assert_eq!(t.keynames.get(&'a').map(String::as_str), Some("甲"));
        assert_eq!(t.max_code_len, 3);
        assert_eq!(t.lookup("ab"), ["果", "菓"]);
        assert!(t.lookup("zz").is_empty());
    }

    #[test]
    fn parse_rejects_table_without_chardef() {
        assert!(CinTable::parse("%keyname begin\na 甲\n%keyname end\n").is_err());
    }

    #[test]
    fn wildcard_matches_any_run_of_keys() {
        let t = toy();
        assert_eq!(t.lookup("a*"), ["日", "果", "菓", "東"]);
        assert_eq!(t.lookup("*c"), ["東", "木"]);
        assert_eq!(t.lookup("a*c"), ["東"]);
    }

    #[test]
    fn typing_shows_keynames_and_candidates() {
        let mut e = CinEngine::new(toy());
        let r = type_keys(&mut e, "ab");
        assert_eq!(r.preedit, "甲乙");
        assert_eq!(r.cursor, 2);
        assert_eq!(r.candidates, ["果", "菓"]);
    }

    #[test]
    fn space_commits_first_and_selkey_selects() {
        let mut e = CinEngine::new(toy());
        type_keys(&mut e, "ab");
        let r = e.handle_key(Key::Space);
        assert_eq!(r.commit, "果");
        assert_eq!(r.preedit, "");
        assert!(r.candidates.is_empty());
        let r = type_keys(&mut e, "ab2");
        assert_eq!(r.commit, "菓");
        // 選字鍵只有 3 個，第 4 個候選用索引選。
        type_keys(&mut e, "a*");
        let r = e.handle_key(Key::Select(3));
        assert_eq!(r.commit, "東");
    }

    #[test]
    fn root_key_wins_over_overlapping_selkey() {
        let mut table = toy();
        table.selkey = vec!['b', 'c'];
        let mut e = CinEngine::new(table);
        let r = type_keys(&mut e, "ab");
        assert!(r.commit.is_empty(), "b 是字根鍵，應加碼而非選字");
        assert_eq!(r.preedit, "甲乙");
        assert_eq!(e.handle_key(Key::Select(1)).commit, "菓");
    }

    #[test]
    fn max_code_length_backspace_esc_and_enter() {
        let mut e = CinEngine::new(toy());
        let r = type_keys(&mut e, "abca");
        assert_eq!(r.preedit, "甲乙丙", "超過最長碼長的鍵忽略");
        let r = e.handle_key(Key::Backspace);
        assert_eq!(r.preedit, "甲乙");
        let r = e.handle_key(Key::Esc);
        assert_eq!(r.preedit, "");
        assert!(r.consumed);
        type_keys(&mut e, "ab");
        assert_eq!(e.handle_key(Key::Enter).commit, "ab");
    }

    #[test]
    fn unconsumed_keys_are_reported() {
        let mut e = CinEngine::new(toy());
        for key in [
            Key::Enter,
            Key::Space,
            Key::Backspace,
            Key::Esc,
            Key::Tab,
            Key::Left,
            Key::Down,
            Key::Char('1'),
            Key::Char('Z'),
            Key::Char('*'),
        ] {
            assert!(!e.handle_key(key).consumed, "{key:?} 沒在組字時應交給 App");
        }
        type_keys(&mut e, "a");
        assert!(!e.handle_key(Key::Tab).consumed, "Tab 一律不吃");
        assert!(e.handle_key(Key::Char('Z')).consumed);
        assert!(e.handle_key(Key::Left).consumed);
    }
}
