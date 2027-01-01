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
//! - 候選顯示中按 `%selkey` 的鍵（沒寫時是 1–9）：選第幾個候選並送出；`Key::Select` 可選任一個。
//!   字根鍵優先：選字鍵若同時是字根鍵，按下時一律加碼，這類表改用 Space 或 `Key::Select` 選字。
//! - Space：送出預設候選（第一個，或常選而取代它的字，見下方「自動選字」）；沒有候選時見下方「查不到字」。
//! - Enter：把已打的鍵原樣送出（例如要打英文）。Backspace 刪最後一鍵，Esc 清除。
//! - Tab 一律不吃。
//!
//! 查不到字：碼打滿最長碼長，或沒打滿就按 Space 時標紅字（[`Engine::dead_code`]）；補打或刪掉一鍵後重新判斷。
//! 含萬用字元的碼只有打滿才標，按 Space 沒有反應。
//! 按 Space 時另外列出差一個字根的字（補救模式）：單字分數（[`Homophones::score`]）高的在前，最多
//! [`MAX_RESCUE`] 個。要先以 [`CinEngine::homophones`] 給索引；沒有索引、沒有這種字或碼中有萬用字元時不列。
//! - `1`–`9`（不看 `%selkey`，是字根鍵也一樣）／`Key::Select`：選字，超出清單的忽略。Space 固定選第一個，不套用常選字。
//! - Esc／Backspace：只關掉清單，碼留著並標紅字。
//! - Tab：照樣不吃，清單留著。其他鍵：先關掉清單，再照一般按鍵處理。
//!
//! 整段組字（[`CinEngine::buffered`]，每張表各自設定）：選到的字先插入組字區的游標處，不送出；
//! 組字區有字時，沒在組字的按鍵也由引擎處理：
//! - Space（沒有碼）：在游標處插入空白。
//! - ↓（沒有碼）：叫出游標前那個字（游標在最前面時是第一個字）的同碼候選來改選；
//!   原樣插入的字元沒有碼，不動作。改選中選字鍵／`Key::Select`／Space／Enter（第一個）換掉那個字，
//!   Esc／Backspace 只關掉候選，其他鍵忽略；改選中選字鍵一律選字（沒有碼可加）。
//! - ← →（沒有碼）：在字之間移動游標。
//! - 表中沒有的可列印字元（沒有碼）：原樣插入游標處。有碼時照舊忽略。
//! - Backspace：有碼時刪最後一鍵，沒有碼時刪游標前的字。Esc：有碼時清掉碼，沒有碼時清空組字區。
//! - Enter：送出組字區；有還沒選字的碼時，碼的原始按鍵放在游標處一起送出。
//! - preedit 是「游標前的字＋字根顯示名稱＋游標後的字」，游標在字根之後。
//!   改選中，[`Engine::focus`] 標出正在改選的字。
//! - [`Engine::composed_text`] 是組字區的文字（不含字根）；失焦時 [`Engine::flush`] 只送出它。
//!
//! 自動選字：常選的字（[`Engine::set_preferred`]）取代第一個候選當預設，候選順序與選字鍵不變
//! （[`Engine::default_candidate`]）；已不在該碼的候選中時忽略。含萬用字元的碼與改選模式維持第一個。
//! 送出時以 [`Engine::take_picks`] 回報選了哪些字；萬用字元查到的、錯字修正換過的、補救模式選的、原樣字元不回報。
//!
//! 錯字修正（只在整段組字時提供）：組字區中選了預設候選的字（用 Space 或選字鍵，`Auto`）是可修正的位置，
//! 候選是同碼字（最多 [`MAX_SAME_CODE`] 個），注音詞庫查到的同音字、近音字（聲調不同、
//! ㄓㄔㄕ↔ㄗㄘㄙ、ㄣ↔ㄥ，見 [`Homophones`]；要先以 [`CinEngine::homophones`] 給索引，表中查不到碼的字略過），
//! 以及差一個字根的字（[`AltKind::NearCode`]：打的碼換一鍵、多一鍵、少一鍵或相鄰兩鍵對調後打出的字，
//! 只收注音詞庫中有讀音的單字，濾掉罕用字；沒有索引時不列）。
//! 用萬用字元、補救模式、預設以外的候選選到的字、改選過或修正過的字、原樣插入的字元都不列入。
//! 套用時連同碼一起換掉：同音、近音字用該字最短的碼，差一個字根的字用查到它的那個碼。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::{fs, io};

use super::bopomofo::Homophones;
use super::{Alt, AltKind, Engine, EngineResponse, Fix, FixSlot, Key, Pick, Preferred};

/// 萬用字元。
const WILDCARD: char = '*';
/// 每個可修正位置最多幾個同碼候選。
pub const MAX_SAME_CODE: usize = 8;
/// 補救模式最多列幾個字：選字鍵 1–9，剛好一頁。
pub const MAX_RESCUE: usize = 9;
/// 表沒寫 `%selkey` 時與補救模式的選字鍵。
const DEFAULT_SELKEY: &str = "123456789";

#[derive(Debug, Default)]
pub struct CinTable {
    pub ename: String,
    pub cname: String,
    /// 選字鍵；沒寫 `%selkey` 時是 1–9。
    pub selkey: Vec<char>,
    /// 字根鍵 → 顯示名稱。
    keynames: HashMap<char, String>,
    /// 依檔案順序的 (碼, 字)，供萬用字元查詢。
    chardef: Vec<(String, String)>,
    /// 碼 → 字（依檔案順序），供一般查詢。
    by_code: HashMap<String, Vec<String>>,
    /// 字 → 最短的碼（一樣長時取先出現的），換成同音字時用。
    by_char: HashMap<String, String>,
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
                        let shorter = table
                            .by_char
                            .get(rest)
                            .is_none_or(|c| head.chars().count() < c.chars().count());
                        if shorter {
                            table.by_char.insert(rest.to_string(), head.to_string());
                        }
                        table.chardef.push((head.to_string(), rest.to_string()));
                    }
                    Section::CharDef => {}
                },
            }
        }
        if table.keynames.is_empty() || table.chardef.is_empty() {
            return Err("缺少 %keyname 或 %chardef 區段".into());
        }
        if table.selkey.is_empty() {
            table.selkey = DEFAULT_SELKEY.chars().collect();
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

    /// 和 `code` 差一步的碼：換一鍵、多一鍵、少一鍵、相鄰兩鍵對調。順序固定，可能重複或含 `code` 自己。
    fn near_codes(&self, code: &str) -> Vec<String> {
        let code: Vec<char> = code.chars().collect();
        let mut keys: Vec<char> = self.keynames.keys().copied().collect();
        keys.sort_unstable();
        let join = |head: &[char], mid: &[char], tail: &[char]| -> String {
            head.iter().chain(mid).chain(tail).collect()
        };
        let mut out = Vec::new();
        for i in 0..code.len() {
            out.extend(keys.iter().map(|&k| join(&code[..i], &[k], &code[i + 1..])));
        }
        for i in 0..=code.len() {
            out.extend(keys.iter().map(|&k| join(&code[..i], &[k], &code[i..])));
        }
        for i in 0..code.len() {
            out.push(join(&code[..i], &[], &code[i + 1..]));
        }
        for i in 1..code.len() {
            let swapped = [code[i], code[i - 1]];
            out.push(join(&code[..i - 1], &swapped, &code[i + 1..]));
        }
        out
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

/// 整段組字時，組字區中的字是怎麼來的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    /// 選了預設候選（用 Space 或選字鍵）：可修正。
    Auto,
    /// 選了預設以外的候選、用萬用字元、在補救模式選的、改選過或修正過。
    Chosen,
    /// 原樣插入的字元。
    Literal,
}

#[derive(Debug, Clone)]
struct Slot {
    text: String,
    /// 這個字的碼；原樣插入的字元是空字串。
    code: String,
    how: How,
    /// `Auto` 字的修正候選與換成它時的碼，插入時算好（不在每個按鍵重算）；其他字是空的。
    alts: Vec<(Alt, String)>,
    /// 用 [`Engine::apply_fixes`] 修正過的字：修正前的字與碼（[`Engine::revert_fixes`] 用）。
    before_fix: Option<(String, String)>,
    /// 送出時怎麼計次（[`Pick::explicit`]）；`None` 不計（原樣字元、錯字修正換過的字、補救模式選的字）。
    explicit: Option<bool>,
}

pub struct CinEngine {
    table: CinTable,
    code: String,
    candidates: Vec<String>,
    /// 補救模式中（見模組說明）`candidates` 各個字實際的碼；空的表示不在補救模式。
    rescue: Vec<String>,
    /// 目前的碼按 Space 查不到字：沒打滿也標紅字。
    missed: bool,
    /// 整段組字：選到的字先留在組字區，Enter 才送出。
    buffered: bool,
    buffer: Vec<Slot>,
    /// 組字區的游標，以字為單位，0..=buffer.len()。
    cursor: usize,
    /// 目前的候選是在改選游標前的字。
    reselect: bool,
    /// 同音、近音字索引，也用來濾掉罕用字；`None` 時修正候選只有同碼字。
    homophones: Option<Arc<Homophones>>,
    /// 上一次改選前後的字（見 [`Engine::take_reselection`]）。
    reselected: Option<(String, String)>,
    /// 常選的字（見 [`Engine::set_preferred`]）。
    preferred: Arc<Preferred>,
    /// 送出了、還沒取出的字（見 [`Engine::take_picks`]）。
    picks: Vec<Pick>,
}

impl CinEngine {
    pub fn new(table: CinTable) -> Self {
        Self {
            table,
            code: String::new(),
            candidates: Vec::new(),
            rescue: Vec::new(),
            missed: false,
            buffered: false,
            buffer: Vec::new(),
            cursor: 0,
            reselect: false,
            homophones: None,
            reselected: None,
            preferred: Arc::default(),
            picks: Vec::new(),
        }
    }

    /// 設定錯字修正用的同音、近音字索引（見模組說明）。
    pub fn homophones(mut self, homophones: Option<Arc<Homophones>>) -> Self {
        self.homophones = homophones;
        self
    }

    /// 開啟或關閉整段組字（見模組說明）。
    pub fn buffered(mut self, on: bool) -> Self {
        self.buffered = on;
        self
    }

    fn set_code(&mut self, code: String) {
        self.candidates = if code.is_empty() {
            Vec::new()
        } else {
            self.table.lookup(&code)
        };
        self.code = code;
        self.rescue.clear();
        self.missed = false;
    }

    /// 有碼、沒有候選時按 Space：標紅字，有差一個字根的字就進入補救模式。
    fn start_rescue(&mut self) {
        if self.table.uses_wildcard(&self.code) {
            return;
        }
        self.missed = true;
        let Some(homophones) = &self.homophones else {
            return;
        };
        let near_codes = self.table.near_codes(&self.code);
        // （字, 碼, 分數）；同一個字只留先查到的碼。
        let mut found: Vec<(&String, &String, f64)> = Vec::new();
        let mut seen = HashSet::new();
        for near in &near_codes {
            for text in self.table.by_code.get(near).into_iter().flatten() {
                if seen.insert(text)
                    && let Some(score) = homophones.score(text)
                {
                    found.push((text, near, score));
                }
            }
        }
        // 穩定排序：同分的照查到的順序。
        found.sort_by(|a, b| b.2.total_cmp(&a.2));
        (self.candidates, self.rescue) = found
            .into_iter()
            .take(MAX_RESCUE)
            .map(|(text, code, _)| (text.clone(), code.clone()))
            .unzip();
    }

    /// 補救模式的按鍵（Tab 除外）。回傳 `None` 表示已離開補救模式，這個鍵要照一般按鍵處理。
    fn handle_rescue_key(&mut self, key: Key) -> Option<EngineResponse> {
        let pick = match key {
            Key::Select(i) => Some(i),
            Key::Space => Some(0),
            Key::Char(c) => DEFAULT_SELKEY.chars().position(|k| k == c),
            _ => None,
        };
        let Some(i) = pick else {
            self.candidates.clear();
            self.rescue.clear();
            return matches!(key, Key::Esc | Key::Backspace)
                .then(|| self.buffered_response(String::new()));
        };
        if let Some(code) = self.rescue.get(i).cloned() {
            let text = self.candidates[i].clone();
            if !self.buffered {
                return Some(self.commit(text));
            }
            self.set_code(String::new());
            self.insert(Slot {
                text,
                code,
                how: How::Chosen,
                alts: Vec::new(),
                before_fix: None,
                explicit: None,
            });
        }
        Some(self.buffered_response(String::new()))
    }

    /// 記下送出的一個字；萬用字元查到的不記。
    fn add_pick(&mut self, code: &str, text: &str, explicit: bool) {
        if self.table.uses_wildcard(code) {
            return;
        }
        if let Some(default) = self.table.by_code.get(code).and_then(|l| l.first()) {
            self.picks.push(Pick {
                key: code.to_string(),
                text: text.to_string(),
                default: default.clone(),
                explicit,
            });
        }
    }

    /// 送出組字區：記下送出的字並清除組字狀態。`raw` 是放在游標處一起送出的原始按鍵。
    fn finish(&mut self, raw: &str) -> String {
        let text = Self::text(&self.buffer[..self.cursor])
            + raw
            + &Self::text(&self.buffer[self.cursor..]);
        for slot in std::mem::take(&mut self.buffer) {
            if let Some(explicit) = slot.explicit {
                self.add_pick(&slot.code, &slot.text, explicit);
            }
        }
        self.clear();
        text
    }

    /// 清除組字狀態；已送出、還沒取出的 `picks` 保留。
    fn clear(&mut self) {
        self.set_code(String::new());
        self.buffer.clear();
        self.cursor = 0;
        self.reselect = false;
        self.reselected = None;
    }

    /// 沒開整段組字時選第 `i` 個候選並送出；沒有這一個時回傳 `None`。
    fn commit_candidate(&mut self, i: usize, explicit: bool) -> Option<EngineResponse> {
        let text = self.candidates.get(i)?.clone();
        let code = std::mem::take(&mut self.code);
        self.add_pick(&code, &text, explicit);
        Some(self.commit(text))
    }

    fn commit(&mut self, text: String) -> EngineResponse {
        self.set_code(String::new());
        EngineResponse {
            consumed: true,
            commit: text,
            ..Default::default()
        }
    }

    /// 字根的顯示名稱。
    fn code_display(&self) -> String {
        self.code
            .chars()
            .map(|c| {
                self.table
                    .keynames
                    .get(&c)
                    .cloned()
                    .unwrap_or(c.to_string())
            })
            .collect()
    }

    fn response(&self) -> EngineResponse {
        let preedit = self.code_display();
        EngineResponse {
            consumed: true,
            cursor: preedit.chars().count(),
            preedit,
            commit: String::new(),
            candidates: self.candidates.clone(),
        }
    }

    fn selkey_index(&self, c: char) -> Option<usize> {
        self.table.selkey.iter().position(|&k| k == c)
    }

    fn text(slots: &[Slot]) -> String {
        slots.iter().map(|s| s.text.as_str()).collect()
    }

    /// 沒開整段組字時組字區是空的，結果和 [`Self::response`] 相同。
    fn buffered_response(&self, commit: String) -> EngineResponse {
        let before = Self::text(&self.buffer[..self.cursor]);
        let keys = self.code_display();
        EngineResponse {
            consumed: true,
            commit,
            cursor: before.chars().count() + keys.chars().count(),
            preedit: before + &keys + &Self::text(&self.buffer[self.cursor..]),
            candidates: self.candidates.clone(),
        }
    }

    fn insert(&mut self, slot: Slot) {
        self.buffer.insert(self.cursor, slot);
        self.cursor += 1;
    }

    /// 把表中沒有的字元（標點、英數、空白）原樣插入組字區。
    fn insert_literal(&mut self, c: char) {
        self.insert(Slot {
            text: c.to_string(),
            code: String::new(),
            how: How::Literal,
            alts: Vec::new(),
            before_fix: None,
            explicit: None,
        });
    }

    /// 選第 `i` 個候選插入組字區；預設候選算 `Auto`（萬用字元查到的除外）。
    /// `explicit`：用選字鍵選的，不是 Space 接受預設。
    fn choose(&mut self, i: usize, explicit: bool) {
        let Some(text) = self.candidates.get(i).cloned() else {
            return;
        };
        let how = if i == self.default_candidate() && !self.table.uses_wildcard(&self.code) {
            How::Auto
        } else {
            How::Chosen
        };
        let code = std::mem::take(&mut self.code);
        self.set_code(String::new());
        let alts = if how == How::Auto {
            self.alts(&text, &code)
        } else {
            Vec::new()
        };
        self.insert(Slot {
            text,
            code,
            how,
            alts,
            before_fix: None,
            explicit: Some(explicit),
        });
    }

    /// 改選的對象：游標前的字，游標在最前面時是第一個字。
    fn reselect_target(&self) -> usize {
        self.cursor.max(1) - 1
    }

    fn start_reselect(&mut self) {
        let slot = &self.buffer[self.reselect_target()];
        if slot.how == How::Literal {
            return;
        }
        self.candidates = self.table.lookup(&slot.code);
        self.reselect = !self.candidates.is_empty();
    }

    fn handle_reselect_key(&mut self, key: Key) {
        let pick = match key {
            Key::Select(i) => Some(i),
            Key::Space | Key::Enter => Some(0),
            Key::Char(c) => self.selkey_index(c),
            Key::Esc | Key::Backspace => {
                self.reselect = false;
                self.candidates.clear();
                None
            }
            _ => None,
        };
        if let Some(text) = pick.and_then(|i| self.candidates.get(i).cloned()) {
            let target = self.reselect_target();
            let before = Self::text(&self.buffer);
            let changed = self.buffer[target].text != text;
            let slot = &mut self.buffer[target];
            slot.text = text;
            slot.how = How::Chosen;
            slot.alts.clear();
            slot.explicit = Some(true);
            self.reselect = false;
            self.candidates.clear();
            if changed {
                self.reselected = Some((before, Self::text(&self.buffer)));
            }
        }
    }

    fn handle_buffered(&mut self, key: Key) -> EngineResponse {
        let idle = self.code.is_empty() && self.buffer.is_empty();
        if key == Key::Tab || (idle && !matches!(key, Key::Char(_))) {
            return EngineResponse::pass();
        }
        if self.reselect {
            self.handle_reselect_key(key);
            return self.buffered_response(String::new());
        }
        let mut commit = String::new();
        match key {
            Key::Select(i) => self.choose(i, true),
            Key::Char(c) => {
                let is_input = self.table.is_key(c) || (c == WILDCARD && !self.code.is_empty());
                match self.selkey_index(c) {
                    Some(i) if !self.table.is_key(c) && i < self.candidates.len() => {
                        self.choose(i, true);
                    }
                    _ if is_input => {
                        if self.code.chars().count() < self.table.max_code_len {
                            let mut code = self.code.clone();
                            code.push(c);
                            self.set_code(code);
                        }
                    }
                    _ if idle => return EngineResponse::pass(),
                    _ if self.code.is_empty() => self.insert_literal(c),
                    _ => {}
                }
            }
            // 字根表用空白上字，沒有字根時空白就是空白，不當改選鍵。
            Key::Space if self.code.is_empty() => self.insert_literal(' '),
            Key::Down if self.code.is_empty() => self.start_reselect(),
            Key::Space if self.candidates.is_empty() => self.start_rescue(),
            Key::Space => self.choose(self.default_candidate(), false),
            Key::Enter => {
                let raw = std::mem::take(&mut self.code);
                commit = self.finish(&raw);
            }
            Key::Backspace => {
                if !self.code.is_empty() {
                    let mut code = self.code.clone();
                    code.pop();
                    self.set_code(code);
                } else if self.cursor > 0 {
                    self.cursor -= 1;
                    self.buffer.remove(self.cursor);
                }
            }
            Key::Esc => {
                if self.code.is_empty() {
                    self.clear();
                } else {
                    self.set_code(String::new());
                }
            }
            Key::Left if self.code.is_empty() => self.cursor = self.cursor.saturating_sub(1),
            Key::Right if self.code.is_empty() => {
                self.cursor = (self.cursor + 1).min(self.buffer.len());
            }
            Key::Tab | Key::Left | Key::Right | Key::Up | Key::Down => {}
        }
        self.buffered_response(commit)
    }

    /// 用 `code` 打出的 `current` 的修正候選與換成它時的碼：同碼字在前，再來是同音字、近音字、
    /// 差一個字根的字，不重複列。
    fn alts(&self, current: &str, code: &str) -> Vec<(Alt, String)> {
        let mut out: Vec<(Alt, String)> = Vec::new();
        let same = self.table.by_code.get(code).into_iter().flatten();
        for text in same.filter(|t| *t != current).take(MAX_SAME_CODE) {
            let alt = Alt {
                text: text.clone(),
                kind: AltKind::SameCode,
            };
            out.push((alt, code.to_string()));
        }
        let Some(homophones) = &self.homophones else {
            return out;
        };
        for alt in homophones.alts(current) {
            if out.iter().any(|(a, _)| a.text == alt.text) {
                continue;
            }
            if let Some(code) = self.table.by_char.get(&alt.text) {
                out.push((alt, code.clone()));
            }
        }
        for near in self.table.near_codes(code) {
            for text in self.table.by_code.get(&near).into_iter().flatten() {
                if text != current
                    && homophones.contains(text)
                    && !out.iter().any(|(a, _)| a.text == *text)
                {
                    let alt = Alt {
                        text: text.clone(),
                        kind: AltKind::NearCode,
                    };
                    out.push((alt, near.clone()));
                }
            }
        }
        out
    }
}

impl Engine for CinEngine {
    fn handle_key(&mut self, key: Key) -> EngineResponse {
        if !self.rescue.is_empty()
            && key != Key::Tab
            && let Some(r) = self.handle_rescue_key(key)
        {
            return r;
        }
        if self.buffered {
            return self.handle_buffered(key);
        }
        if key == Key::Tab || (self.code.is_empty() && !matches!(key, Key::Char(_))) {
            return EngineResponse::pass();
        }
        match key {
            Key::Select(i) => {
                if let Some(r) = self.commit_candidate(i, true) {
                    return r;
                }
            }
            Key::Char(c) => {
                if !self.table.is_key(c)
                    && let Some(i) = self.table.selkey.iter().position(|&k| k == c)
                    && let Some(r) = self.commit_candidate(i, true)
                {
                    return r;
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
                if let Some(r) = self.commit_candidate(self.default_candidate(), false) {
                    return r;
                }
                self.start_rescue();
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
        self.clear();
    }

    /// 整段組字時是組字區的文字（不含字根）；否則是空字串。
    fn composed_text(&self) -> String {
        Self::text(&self.buffer)
    }

    /// 還沒選字的碼丟掉，不計次。
    fn flush(&mut self) -> String {
        self.finish("")
    }

    fn take_picks(&mut self) -> Vec<Pick> {
        std::mem::take(&mut self.picks)
    }

    fn set_preferred(&mut self, preferred: Arc<Preferred>) {
        self.preferred = preferred;
    }

    /// 常選字在候選中的位置；改選模式、補救模式與萬用字元維持第一個。
    fn default_candidate(&self) -> usize {
        if self.reselect || !self.rescue.is_empty() || self.table.uses_wildcard(&self.code) {
            return 0;
        }
        self.preferred
            .get(&self.code)
            .and_then(|text| self.candidates.iter().position(|c| c == text))
            .unwrap_or(0)
    }

    /// 表的選字鍵；補救模式用 1–9。
    fn select_keys(&self) -> String {
        if !self.rescue.is_empty() {
            DEFAULT_SELKEY.to_string()
        } else {
            self.table.selkey.iter().collect()
        }
    }

    /// 整段組字改選中：標示正在改選的字。
    fn focus(&self) -> Option<(usize, usize)> {
        if !self.reselect {
            return None;
        }
        let target = self.reselect_target();
        let start = Self::text(&self.buffer[..target]).chars().count();
        Some((start, self.buffer[target].text.chars().count()))
    }

    /// 還沒打滿時查不到字不算，可能只是還沒打完；按了 Space 才算。補救模式列出候選時不標。
    fn dead_code(&self) -> Option<(usize, usize)> {
        if self.code.is_empty()
            || !self.candidates.is_empty()
            || (!self.missed && self.code.chars().count() < self.table.max_code_len)
        {
            return None;
        }
        let start = Self::text(&self.buffer[..self.cursor]).chars().count();
        Some((start, self.code_display().chars().count()))
    }

    fn fix_slots(&self) -> Vec<FixSlot> {
        self.fix_slots_with(&|_| Vec::new())
    }

    /// `targets` 給的字有碼（表中查得到）而且不在原本的候選中時，加在最後（[`AltKind::Learned`]）。
    fn fix_slots_with(&self, targets: &dyn Fn(char) -> Vec<char>) -> Vec<FixSlot> {
        let mut out = Vec::new();
        let mut start = 0;
        for slot in &self.buffer {
            if slot.how == How::Auto {
                let mut alts: Vec<Alt> = slot.alts.iter().map(|(a, _)| a.clone()).collect();
                let mut chars = slot.text.chars();
                if let (Some(ch), None) = (chars.next(), chars.next()) {
                    for to in targets(ch).into_iter().map(String::from) {
                        if self.table.by_char.contains_key(&to)
                            && !alts.iter().any(|a| a.text == to)
                        {
                            alts.push(Alt {
                                text: to,
                                kind: AltKind::Learned,
                            });
                        }
                    }
                }
                if !alts.is_empty() {
                    out.push(FixSlot {
                        start,
                        text: slot.text.clone(),
                        alts,
                    });
                }
            }
            start += slot.text.chars().count();
        }
        out
    }

    fn take_reselection(&mut self) -> Option<(String, String)> {
        self.reselected.take()
    }

    fn apply_fixes(&mut self, fixes: &[Fix]) -> EngineResponse {
        let mut changes = Vec::new();
        let mut start = 0;
        for (i, slot) in self.buffer.iter().enumerate() {
            let fix = fixes
                .iter()
                .find(|f| f.start == start && f.from == slot.text && slot.how == How::Auto);
            // 常改成的字不在原本的候選中，用該字最短的碼。
            if let Some(fix) = fix
                && let Some(code) = slot
                    .alts
                    .iter()
                    .find(|(a, _)| a.text == fix.to)
                    .map(|(_, code)| code)
                    .or_else(|| self.table.by_char.get(&fix.to))
            {
                changes.push((i, fix.to.clone(), code.clone()));
            }
            start += slot.text.chars().count();
        }
        for (i, text, code) in changes {
            let old = &self.buffer[i];
            self.buffer[i] = Slot {
                text,
                code,
                how: How::Chosen,
                alts: Vec::new(),
                before_fix: Some((old.text.clone(), old.code.clone())),
                explicit: None,
            };
        }
        self.buffered_response(String::new())
    }

    fn revert_fixes(&mut self, fixes: &[Fix]) -> EngineResponse {
        let mut start = 0;
        for slot in &mut self.buffer {
            let len = slot.text.chars().count();
            if let Some((text, code)) = &slot.before_fix
                && fixes
                    .iter()
                    .any(|f| f.start == start && f.from == slot.text && f.to == *text)
            {
                slot.text = text.clone();
                slot.code = code.clone();
                slot.before_fix = None;
                // 改回原本的字要計次，但不算使用者明確選的。
                slot.explicit = Some(false);
            }
            start += len;
        }
        self.buffered_response(String::new())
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

    /// 沒寫 `%selkey`（或寫了沒有值）時用 1–9 選字；是字根鍵的數字仍當字根。
    #[test]
    fn digits_select_without_selkey() {
        let body = "%keyname begin\na 甲\n2 乙\n%keyname end\n\
                    %chardef begin\na 日\na 曰\na 月\na2 明\n%chardef end\n";
        for header in ["", "%selkey\n"] {
            let engine = || CinEngine::new(CinTable::parse(&format!("{header}{body}")).unwrap());
            let mut e = engine();
            assert_eq!(e.select_keys(), "123456789");
            assert_eq!(type_keys(&mut e, "a3").commit, "月");
            assert_eq!(type_keys(&mut e, "a2").candidates, ["明"], "2 是字根鍵");

            let mut e = engine().buffered(true);
            assert_eq!(type_keys(&mut e, "a3").preedit, "月");
            e.handle_key(Key::Down);
            assert_eq!(type_keys(&mut e, "1").preedit, "日", "改選");
        }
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
    fn dead_code_needs_full_length_and_no_candidates() {
        let mut e = CinEngine::new(toy());
        assert_eq!(e.dead_code(), None);
        type_keys(&mut e, "dd");
        assert_eq!(e.dead_code(), None, "還沒打滿");
        type_keys(&mut e, "d");
        assert_eq!(e.dead_code(), Some((0, 3)));
        type_keys(&mut e, "a");
        assert_eq!(e.dead_code(), Some((0, 3)), "多打的鍵忽略，仍要提示");
        e.handle_key(Key::Backspace);
        assert_eq!(e.dead_code(), None);
        type_keys(&mut e, "d");
        e.handle_key(Key::Esc);
        assert_eq!(e.dead_code(), None);
        type_keys(&mut e, "abc");
        assert_eq!(e.dead_code(), None, "滿碼但有字");
    }

    #[test]
    fn dead_code_range_uses_displayed_names() {
        let mut table = toy();
        table.keynames.insert('d', "丁丁".into());
        let mut e = CinEngine::new(table);
        let r = type_keys(&mut e, "abd");
        assert_eq!(r.preedit, "甲乙丁丁");
        assert_eq!(e.dead_code(), Some((0, 4)));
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

    // ---- 整段組字 ----

    fn buffered() -> CinEngine {
        CinEngine::new(toy()).buffered(true)
    }

    fn keys(e: &mut CinEngine, keys: &[Key]) -> EngineResponse {
        let mut last = EngineResponse::pass();
        for &k in keys {
            last = e.handle_key(k);
        }
        last
    }

    #[test]
    fn buffered_selection_stays_until_enter() {
        let mut e = buffered();
        let r = type_keys(&mut e, "a ab2");
        assert!(r.commit.is_empty());
        assert_eq!(r.preedit, "日菓");
        assert_eq!(r.cursor, 2);
        assert!(r.candidates.is_empty());
        assert_eq!(e.composed_text(), "日菓");
        let r = type_keys(&mut e, "c");
        assert_eq!(r.preedit, "日菓丙", "字根顯示在游標處");
        assert_eq!(e.composed_text(), "日菓", "組好的句子不含字根");
        let r = e.handle_key(Key::Space);
        assert_eq!(r.preedit, "日菓木");
        let r = e.handle_key(Key::Enter);
        assert_eq!(r.commit, "日菓木");
        assert_eq!(r.preedit, "");
        assert!(r.consumed);
        assert!(
            !e.handle_key(Key::Enter).consumed,
            "空了之後 Enter 交給 App"
        );
    }

    #[test]
    fn buffered_arrows_move_cursor_and_insert_there() {
        let mut e = buffered();
        type_keys(&mut e, "a c ");
        e.handle_key(Key::Left);
        let r = type_keys(&mut e, "d");
        assert_eq!(r.preedit, "日丁木");
        assert_eq!(r.cursor, 2);
        let r = e.handle_key(Key::Space);
        assert_eq!(r.preedit, "日火木");
        assert_eq!(r.cursor, 2);
        // 有碼時 ← → 不動游標。
        type_keys(&mut e, "a");
        let r = e.handle_key(Key::Left);
        assert_eq!(r.preedit, "日火甲木");
        e.handle_key(Key::Esc);
        let r = keys(&mut e, &[Key::Left, Key::Left, Key::Left, Key::Right]);
        assert_eq!(r.cursor, 1, "游標停在邊界");
    }

    #[test]
    fn buffered_space_without_code_inserts_a_space() {
        let mut e = buffered();
        type_keys(&mut e, "a c ");
        e.handle_key(Key::Left);
        let r = e.handle_key(Key::Space);
        assert_eq!((r.preedit.as_str(), r.cursor), ("日 木", 2), "插入游標處");
        assert!(r.candidates.is_empty() && r.commit.is_empty());
        assert_eq!(e.handle_key(Key::Space).preedit, "日  木", "可以連打");
        assert!(
            e.handle_key(Key::Down).candidates.is_empty(),
            "空白不能改選"
        );
        assert_eq!(e.handle_key(Key::Backspace).preedit, "日 木");
        assert_eq!(e.handle_key(Key::Enter).commit, "日 木");
        // 改選中空白仍選第一個候選。
        type_keys(&mut e, "ab ");
        e.handle_key(Key::Down);
        let r = e.handle_key(Key::Space);
        assert_eq!(r.preedit, "果");
        assert!(r.candidates.is_empty());
    }

    #[test]
    fn buffered_down_reselects_char_before_cursor() {
        let mut e = buffered();
        type_keys(&mut e, "ab a ");
        e.handle_key(Key::Left);
        let r = e.handle_key(Key::Down);
        assert_eq!(r.candidates, ["果", "菓"]);
        let r = type_keys(&mut e, "2");
        assert_eq!(r.preedit, "菓日");
        assert!(r.candidates.is_empty());
        // 改選中 Esc 只關掉候選。
        assert!(!e.handle_key(Key::Down).candidates.is_empty());
        let r = e.handle_key(Key::Esc);
        assert!(r.candidates.is_empty());
        assert_eq!(r.preedit, "菓日");
        // 游標在最前面時改選第一個字。
        e.handle_key(Key::Left);
        e.handle_key(Key::Down);
        let r = e.handle_key(Key::Select(0));
        assert_eq!(r.preedit, "果日");
    }

    #[test]
    fn buffered_focus_marks_reselect_target_and_enter_picks_first() {
        let mut e = buffered();
        type_keys(&mut e, "ab a ");
        assert_eq!(e.focus(), None, "游標在最後時不標示");
        e.handle_key(Key::Left);
        assert_eq!(e.focus(), None, "只移動游標不標示");
        e.handle_key(Key::Down);
        assert_eq!(e.focus(), Some((0, 1)), "標示正在改選的字（游標前）");
        e.handle_key(Key::Esc);
        assert_eq!(e.focus(), None, "取消改選後不標示");
        type_keys(&mut e, "c");
        assert_eq!(e.focus(), None, "有碼時不標示");
        e.handle_key(Key::Esc);
        e.handle_key(Key::Right);
        e.handle_key(Key::Down);
        assert_eq!(e.focus(), Some((1, 1)), "改選中游標在最後也標示");
        let r = e.handle_key(Key::Enter);
        assert_eq!(r.preedit, "果日", "改選中 Enter 選第一個");
        assert!(r.commit.is_empty());
        assert_eq!(e.focus(), None);
    }

    #[test]
    fn buffered_dead_code_covers_only_the_code() {
        let mut e = buffered();
        type_keys(&mut e, "a c ");
        e.handle_key(Key::Left);
        let r = type_keys(&mut e, "abd");
        assert_eq!(r.preedit, "日甲乙丁木");
        assert_eq!(e.dead_code(), Some((1, 3)));
        e.handle_key(Key::Esc);
        assert_eq!(e.dead_code(), None);
    }

    #[test]
    fn select_keys_follow_selkey() {
        assert_eq!(buffered().select_keys(), "123");
    }

    #[test]
    fn buffered_literal_chars_are_inserted() {
        let mut e = buffered();
        assert!(!e.handle_key(Key::Char('Z')).consumed, "空的時候交給 App");
        type_keys(&mut e, "a ");
        let r = type_keys(&mut e, "，1");
        assert_eq!(
            r.preedit, "日，1",
            "表中沒有的字元與沒有候選時的選字鍵原樣插入"
        );
        // 原樣插入的字元沒有碼，↓ 不改選。
        let r = e.handle_key(Key::Down);
        assert!(r.candidates.is_empty());
        // 有碼時忽略。
        type_keys(&mut e, "a");
        let r = type_keys(&mut e, "Z");
        assert_eq!(r.preedit, "日，1甲");
    }

    #[test]
    fn buffered_backspace_and_esc_in_order() {
        let mut e = buffered();
        type_keys(&mut e, "a c ab");
        let r = e.handle_key(Key::Backspace);
        assert_eq!(r.preedit, "日木甲", "先刪碼");
        e.handle_key(Key::Backspace);
        let r = e.handle_key(Key::Backspace);
        assert_eq!(r.preedit, "日", "沒碼時刪游標前的字");
        type_keys(&mut e, "c");
        let r = e.handle_key(Key::Esc);
        assert_eq!(r.preedit, "日", "有碼時 Esc 只清碼");
        let r = e.handle_key(Key::Esc);
        assert_eq!(r.preedit, "");
        assert!(r.consumed);
        assert!(!e.handle_key(Key::Backspace).consumed, "全空時交給 App");
        assert!(!e.handle_key(Key::Esc).consumed);
    }

    #[test]
    fn buffered_enter_commits_pending_code_at_cursor() {
        let mut e = buffered();
        type_keys(&mut e, "a c ");
        e.handle_key(Key::Left);
        type_keys(&mut e, "ab");
        assert_eq!(e.handle_key(Key::Enter).commit, "日ab木");
    }

    #[test]
    fn buffered_flush_drops_pending_code() {
        let mut e = buffered();
        type_keys(&mut e, "a ab");
        assert_eq!(e.flush(), "日");
        assert!(!e.handle_key(Key::Backspace).consumed, "已清空");
        let mut plain = CinEngine::new(toy());
        type_keys(&mut plain, "ab");
        assert_eq!(plain.flush(), "", "沒開整段組字時不送出字根");
    }

    #[test]
    fn buffered_tab_is_never_consumed() {
        let mut e = buffered();
        type_keys(&mut e, "a ");
        assert!(!e.handle_key(Key::Tab).consumed);
    }

    // ---- 錯字修正 ----

    /// 「在」有兩個碼（最短的是 ad），「債」不在表中。
    const SOUND: &str = "%selkey 123\n%keyname begin\na 甲\ns 乙\nd 丙\np 丁\n%keyname end\n\
        %chardef begin\nas 再\nas 載\nasd 在\nad 在\nap 仔\nd 二\nppp 一\n%chardef end\n";
    const SOUND_DICT: &str = "\
ㄗㄞˋ 再 -3.0
ㄗㄞˋ 在 -2.5
ㄗㄞˋ 載 -3.5
ㄗㄞˇ 仔 -4.0
ㄓㄞˋ 債 -3.8
ㄦˋ 二 -3.0
ㄧ 一 -3.0
";

    fn sound_engine() -> CinEngine {
        let dict = super::super::bopomofo::Dictionary::parse(SOUND_DICT);
        CinEngine::new(CinTable::parse(SOUND).unwrap())
            .buffered(true)
            .homophones(Some(Arc::new(Homophones::from_dictionary(&dict))))
    }

    #[test]
    fn fix_slots_list_only_auto_chars() {
        let mut e = sound_engine();
        type_keys(&mut e, "as as2，ppp ");
        let slots = e.fix_slots();
        // 第 2 個字選了第 2 個候選（Chosen）、「，」原樣插入，都不列入；「一」沒有任何候選也不列入。
        assert_eq!(slots.len(), 1);
        assert_eq!((slots[0].start, slots[0].text.as_str()), (0, "再"));
        let alts: Vec<(&str, AltKind)> = slots[0]
            .alts
            .iter()
            .map(|a| (a.text.as_str(), a.kind))
            .collect();
        // 同碼字在前（「載」不重複列為同音），再來是同音、近音；不在表中的「債」略過。
        assert_eq!(
            alts,
            [
                ("載", AltKind::SameCode),
                ("在", AltKind::Homophone),
                ("仔", AltKind::NearHomophone),
            ]
        );
        // 改選過的字也不列入。
        e.handle_key(Key::Left);
        e.handle_key(Key::Left);
        e.handle_key(Key::Left);
        e.handle_key(Key::Down);
        e.handle_key(Key::Select(0));
        assert!(e.fix_slots().is_empty());
    }

    #[test]
    fn without_homophones_only_same_code() {
        let mut e = CinEngine::new(CinTable::parse(SOUND).unwrap()).buffered(true);
        type_keys(&mut e, "as ");
        let alts: Vec<String> = e.fix_slots()[0]
            .alts
            .iter()
            .map(|a| a.text.clone())
            .collect();
        assert_eq!(alts, ["載"]);
    }

    /// 以 asd（天）為準：asp 換一鍵、asdp 多一鍵、as 少一鍵、sad 對調；app 差兩步，aad 的字沒有讀音。
    const NEAR: &str = "%selkey 123\n%keyname begin\na 甲\ns 乙\nd 丙\np 丁\n%keyname end\n\
        %chardef begin\nasd 天\nasd 田\nad 添\nasp 地\nasdp 人\nasdd 地\nas 和\nsad 山\nsad 仙\np 山\n\
        app 水\naad 罕\n%chardef end\n";
    const NEAR_DICT: &str = "\
ㄊㄧㄢ 天 -3.0
ㄊㄧㄢ 添 -4.0
ㄉㄧˋ 地 -3.0
ㄖㄣˊ 人 -3.0
ㄏㄜˊ 和 -3.0
ㄕㄢ 山 -3.0
ㄕㄨㄟˇ 水 -3.0
";

    #[test]
    fn near_codes_are_one_step_away_and_apply_with_their_code() {
        let dict = super::super::bopomofo::Dictionary::parse(NEAR_DICT);
        let mut e = CinEngine::new(CinTable::parse(NEAR).unwrap())
            .buffered(true)
            .homophones(Some(Arc::new(Homophones::from_dictionary(&dict))));
        type_keys(&mut e, "asd ");
        let slots = e.fix_slots();
        let alts: Vec<(&str, AltKind)> = slots[0]
            .alts
            .iter()
            .map(|a| (a.text.as_str(), a.kind))
            .collect();
        // 「添」也差一步，但已是同音候選，不重複列；「地」有兩個差一步的碼，只列一次。
        assert_eq!(
            alts,
            [
                ("田", AltKind::SameCode),
                ("添", AltKind::Homophone),
                ("地", AltKind::NearCode),
                ("人", AltKind::NearCode),
                ("和", AltKind::NearCode),
                ("山", AltKind::NearCode),
            ]
        );
        let fix = |from: &str, to: &str| Fix {
            start: 0,
            from: from.into(),
            to: to.into(),
            source: super::super::FixSource::Local,
        };
        // 換成查到「山」的碼 sad，不是「山」最短的碼 p。
        assert_eq!(e.apply_fixes(&[fix("天", "山")]).preedit, "山");
        assert_eq!(e.handle_key(Key::Down).candidates, ["山", "仙"]);
        e.handle_key(Key::Esc);
        assert_eq!(e.revert_fixes(&[fix("山", "天")]).preedit, "天");
        assert_eq!(e.handle_key(Key::Down).candidates, ["天", "田"]);
    }

    #[test]
    fn learned_targets_join_fix_slots_and_apply_with_their_code() {
        let mut e = sound_engine();
        type_keys(&mut e, "as d ");
        // 「二」不是同音、同碼字但表中有碼；「在」已是同音候選，不重複列；「債」表中沒有，略過。
        let targets = |c: char| {
            if c == '再' {
                vec!['二', '在', '債']
            } else {
                Vec::new()
            }
        };
        let slots = e.fix_slots_with(&targets);
        let alts: Vec<(&str, AltKind)> = slots[0]
            .alts
            .iter()
            .map(|a| (a.text.as_str(), a.kind))
            .collect();
        assert_eq!(
            alts,
            [
                ("載", AltKind::SameCode),
                ("在", AltKind::Homophone),
                ("仔", AltKind::NearHomophone),
                ("二", AltKind::Learned),
            ]
        );
        let r = e.apply_fixes(&[Fix {
            start: 0,
            from: "再".into(),
            to: "二".into(),
            source: super::super::FixSource::Local,
        }]);
        assert_eq!(r.preedit, "二二");
    }

    #[test]
    fn revert_restores_char_and_code_and_fixes_it() {
        let mut e = sound_engine();
        type_keys(&mut e, "as d ");
        let fix = |from: &str, to: &str| Fix {
            start: 0,
            from: from.into(),
            to: to.into(),
            source: super::super::FixSource::Local,
        };
        e.apply_fixes(&[fix("再", "在")]);
        assert_eq!(
            e.revert_fixes(&[fix("在", "載")]).preedit,
            "在二",
            "對不上套用前的字就不動"
        );
        assert_eq!(e.revert_fixes(&[fix("在", "再")]).preedit, "再二");
        assert!(e.fix_slots().iter().all(|s| s.start != 0), "復原後固定");
        // 碼也換回原本的 as：改選時列出 as 的候選。
        e.handle_key(Key::Left);
        assert_eq!(e.handle_key(Key::Down).candidates, ["再", "載"]);
    }

    #[test]
    fn reselection_reports_old_and_new_char() {
        let mut e = sound_engine();
        type_keys(&mut e, "as ");
        e.handle_key(Key::Down);
        e.handle_key(Key::Select(0));
        assert_eq!(e.take_reselection(), None, "選回同一個字不算");
        e.handle_key(Key::Down);
        e.handle_key(Key::Select(1));
        assert_eq!(e.take_reselection(), Some(("再".into(), "載".into())));
    }

    #[test]
    fn apply_fixes_replaces_char_and_code() {
        let mut e = sound_engine();
        type_keys(&mut e, "as d ");
        let fix = |start, from: &str, to: &str| Fix {
            start,
            from: from.into(),
            to: to.into(),
            source: super::super::FixSource::Local,
        };
        let r = e.apply_fixes(&[fix(0, "再", "在"), fix(1, "不對", "一")]);
        assert_eq!(r.preedit, "在二", "from 對不上的修正略過");
        assert!(r.commit.is_empty());
        assert!(
            e.fix_slots().iter().all(|s| s.start != 0),
            "修正過的字不再列入"
        );
        // 碼也換成「在」最短的碼 ad：改選時列出 ad 的候選。
        e.handle_key(Key::Left);
        assert_eq!(e.handle_key(Key::Down).candidates, ["在"]);
    }

    // ---- 補救模式 ----

    /// 打的碼是 as（表中沒有）：fs、ad 換一鍵，asf 多一鍵，s 少一鍵，sa 對調；df 差兩步。
    /// 「地」最短的碼是 f，差一步的是 fs 與 asf。「罕」「堆」沒有讀音，「天地」不是單字。
    const RESCUE: &str = "%selkey 1xy\n%keyname begin\na 甲\ns 乙\nd 丙\nf 丁\n%keyname end\n\
        %chardef begin\nf 地\nfs 地\nfs 堆\nasf 地\ns 人\nsa 山\nad 天\naa 罕\naf 天地\ndf 水\n%chardef end\n";
    /// 「天」最高分的讀音排第一；「人」「山」同分。
    const RESCUE_DICT: &str = "\
ㄊㄧㄢˊ 天 -6.0
ㄊㄧㄢ 天 -2.0
ㄉㄧˋ 地 -3.0
ㄖㄣˊ 人 -4.0
ㄕㄢ 山 -4.0
ㄕㄨㄟˇ 水 -1.0
ㄊㄧㄢ-ㄉㄧˋ 天地 -1.0
";

    fn rescue_engine_of(table: &str, dict: &str, buffered: bool) -> CinEngine {
        let dict = super::super::bopomofo::Dictionary::parse(dict);
        CinEngine::new(CinTable::parse(table).unwrap())
            .buffered(buffered)
            .homophones(Some(Arc::new(Homophones::from_dictionary(&dict))))
    }

    fn rescue_engine(buffered: bool) -> CinEngine {
        rescue_engine_of(RESCUE, RESCUE_DICT, buffered)
    }

    #[test]
    fn space_on_missing_code_lists_near_chars_by_score() {
        for on in [false, true] {
            let mut e = rescue_engine(on);
            prefer(&mut e, "as", "人");
            assert_eq!(e.handle_key(Key::Char('a')).preedit, "甲");
            assert!(type_keys(&mut e, "s").candidates.is_empty());
            assert_eq!(e.dead_code(), None, "還沒打滿，也還沒按 Space");
            let r = e.handle_key(Key::Space);
            assert!(r.consumed && r.commit.is_empty());
            assert_eq!((r.preedit.as_str(), r.cursor), ("甲乙", 2));
            assert_eq!(r.candidates, ["天", "地", "人", "山"]);
            assert_eq!(e.default_candidate(), 0, "不看常選字");
            assert_eq!(e.select_keys(), "123456789");
            assert_eq!(e.dead_code(), None, "列出候選時不標紅字");
            assert_eq!(e.focus(), None);
            let r = e.handle_key(Key::Space);
            assert_eq!(r.commit + &r.preedit, "天", "Space 選第一個");
            assert!(r.candidates.is_empty());
            assert_eq!(e.select_keys(), "1xy");
        }
    }

    #[test]
    fn rescue_lists_at_most_nine() {
        let (mut table, mut dict) = (String::new(), String::new());
        for (i, c) in "一二三四五六七八九十甲乙".chars().enumerate() {
            table.push_str(&format!("ab {c}\n"));
            dict.push_str(&format!("ㄅ {c} -{}.0\n", 20 - i));
        }
        let table = format!(
            "%keyname begin\na 甲\nb 乙\n%keyname end\n%chardef begin\n{table}%chardef end\n"
        );
        let mut e = rescue_engine_of(&table, &dict, false);
        let r = type_keys(&mut e, "aa ");
        assert_eq!(r.candidates.concat(), "乙甲十九八七六五四");
        assert_eq!(type_keys(&mut e, "9").commit, "四");
    }

    #[test]
    fn rescue_digits_select_even_when_they_are_roots() {
        // 沒有 %selkey，數字是字根鍵。打的 12 差一步的有 11、2。
        let table = "%keyname begin\n1 甲\n2 乙\n3 丙\n%keyname end\n\
            %chardef begin\n11 天\n2 地\n333 水\n%chardef end\n";
        for on in [false, true] {
            let mut e = rescue_engine_of(table, RESCUE_DICT, on);
            let list = type_keys(&mut e, "12 ");
            assert_eq!(list.candidates, ["天", "地"]);
            assert_eq!(type_keys(&mut e, "39"), list, "超出清單的數字忽略");
            assert_eq!(e.handle_key(Key::Select(2)), list);
            let r = type_keys(&mut e, "2");
            assert_eq!(r.commit + &r.preedit, "地");
            type_keys(&mut e, "12 ");
            let r = e.handle_key(Key::Select(0));
            assert!((r.commit + &r.preedit).ends_with("天"));
        }
    }

    /// `%selkey` 的其他字元在補救模式不選字，當一般按鍵：先關清單，有碼時忽略。
    #[test]
    fn rescue_ignores_table_selkeys() {
        for on in [false, true] {
            let mut e = rescue_engine(on);
            type_keys(&mut e, "as ");
            let r = type_keys(&mut e, "x");
            assert!(r.consumed && r.commit.is_empty() && r.candidates.is_empty());
            assert_eq!(r.preedit, "甲乙");
            assert_eq!(e.dead_code(), Some((0, 2)));
        }
    }

    #[test]
    fn rescue_esc_and_backspace_only_close_the_list() {
        for (on, key) in [
            (false, Key::Esc),
            (false, Key::Backspace),
            (true, Key::Esc),
            (true, Key::Backspace),
        ] {
            let mut e = rescue_engine(on);
            type_keys(&mut e, "as ");
            let r = e.handle_key(key);
            assert!(r.consumed && r.commit.is_empty() && r.candidates.is_empty());
            assert_eq!(r.preedit, "甲乙");
            assert_eq!(e.dead_code(), Some((0, 2)));
            assert_eq!(e.select_keys(), "1xy");
            // 再按一次 Space 又列出來；關掉後 Backspace 照常刪一鍵，紅字消失。
            assert_eq!(e.handle_key(Key::Space).candidates.len(), 4);
            e.handle_key(key);
            assert_eq!(e.handle_key(Key::Backspace).preedit, "甲");
            assert_eq!(e.dead_code(), None);
        }
    }

    #[test]
    fn rescue_tab_passes_without_changing_state() {
        for on in [false, true] {
            let mut e = rescue_engine(on);
            type_keys(&mut e, "as ");
            assert_eq!(e.handle_key(Key::Tab), EngineResponse::pass());
            assert_eq!(e.select_keys(), "123456789");
            let r = type_keys(&mut e, "2");
            assert_eq!(r.commit + &r.preedit, "地", "清單還在");
        }
    }

    #[test]
    fn typing_on_after_missed_code_is_normal_input() {
        for on in [false, true] {
            // 清單開著時補打：先離開補救模式。
            let mut e = rescue_engine(on);
            type_keys(&mut e, "as ");
            let r = type_keys(&mut e, "f");
            assert_eq!(r.preedit, "甲乙丁");
            assert_eq!(r.candidates, ["地"]);
            assert_eq!((e.dead_code(), e.select_keys()), (None, "1xy".into()));
            let r = e.handle_key(Key::Space);
            assert_eq!(r.commit + &r.preedit, "地");
            assert_eq!(e.flush(), if on { "地" } else { "" });
            assert_eq!(e.take_picks(), [pick("asf", "地", "地", false)]);
            // 沒有索引：只有紅字，補打後消失。
            let mut e = CinEngine::new(CinTable::parse(RESCUE).unwrap()).buffered(on);
            let r = type_keys(&mut e, "as ");
            assert!(r.consumed && r.candidates.is_empty());
            assert_eq!(e.dead_code(), Some((0, 2)));
            assert_eq!(type_keys(&mut e, "f").candidates, ["地"]);
            assert_eq!(e.dead_code(), None);
        }
    }

    #[test]
    fn rescue_without_results_only_turns_red() {
        // dd 差一步的有 ad、df，這份詞庫都沒收錄。
        let mut e = rescue_engine_of(RESCUE, "ㄖㄣˊ 人 -4.0\n", false);
        assert!(type_keys(&mut e, "dd ").candidates.is_empty());
        assert_eq!(e.dead_code(), Some((0, 2)));
        assert_eq!(e.select_keys(), "1xy");
        assert_eq!(e.handle_key(Key::Esc).preedit, "", "沒有清單，Esc 清掉碼");
        assert_eq!(e.dead_code(), None);
    }

    /// 打滿的碼本來就有紅字；列清單時不標，離開後又標。
    #[test]
    fn rescue_on_full_length_code() {
        let mut e = rescue_engine(false);
        type_keys(&mut e, "asd");
        assert_eq!(e.dead_code(), Some((0, 3)));
        // 換一鍵 asf（地）、少一鍵 ad（天）。
        assert_eq!(e.handle_key(Key::Space).candidates, ["天", "地"]);
        assert_eq!(e.dead_code(), None);
        let r = type_keys(&mut e, "a");
        assert_eq!(r.preedit, "甲乙丙", "多打的鍵照舊忽略");
        assert!(r.candidates.is_empty());
        assert_eq!(e.dead_code(), Some((0, 3)));
    }

    /// 含萬用字元、查不到字的碼按 Space 維持原本的樣子：忽略，不列字也不標紅字。`*` 是字根時照常補救。
    #[test]
    fn wildcard_code_is_not_rescued_unless_it_is_a_root() {
        // 最長碼長改成 4，下面的 d*s 就還沒打滿。
        let table = RESCUE.replace("df 水", "dfff 水");
        for on in [false, true] {
            let mut e = rescue_engine_of(&table, RESCUE_DICT, on);
            let r = type_keys(&mut e, "d*s ");
            assert!(r.consumed && r.candidates.is_empty());
            assert_eq!(r.preedit, "丙*乙");
            assert_eq!((e.dead_code(), e.select_keys()), (None, "1xy".into()));

            let table = "%keyname begin\na 甲\n* 星\n%keyname end\n\
                %chardef begin\naa 天\n%chardef end\n";
            let mut e = rescue_engine_of(table, RESCUE_DICT, on);
            assert_eq!(type_keys(&mut e, "a* ").candidates, ["天"]);
        }
    }

    #[test]
    fn rescued_chars_are_not_picks_until_reselected() {
        // 沒開整段組字：直接送出，不計次。
        let mut e = rescue_engine(false);
        assert_eq!(type_keys(&mut e, "as 2").commit, "地");
        assert!(e.take_picks().is_empty());

        // 整段組字：Enter、失焦送出都不計，也不列入錯字修正。
        let mut e = rescue_engine(true);
        assert_eq!(type_keys(&mut e, "as 2s ").preedit, "地人");
        assert!(e.fix_slots().iter().all(|s| s.start != 0));
        assert_eq!(e.handle_key(Key::Enter).commit, "地人");
        let other = [pick("s", "人", "人", false)];
        assert_eq!(e.take_picks(), other);
        type_keys(&mut e, "as 2s ");
        assert_eq!(e.flush(), "地人");
        assert_eq!(e.take_picks(), other);

        // 改選列出實際命中的碼 fs 的候選（不是最短的 f），之後恢復計次。
        type_keys(&mut e, "as 2");
        assert_eq!(e.handle_key(Key::Down).candidates, ["地", "堆"]);
        assert_eq!(e.select_keys(), "1xy", "改選用表的選字鍵");
        assert_eq!(e.focus(), Some((0, 1)));
        assert_eq!(type_keys(&mut e, "x").preedit, "堆");
        // 改選過後再進補救模式，兩者互不影響。
        assert_eq!(type_keys(&mut e, "as ").candidates.len(), 4);
        assert_eq!(e.focus(), None);
        assert_eq!(e.handle_key(Key::Esc).preedit, "堆甲乙");
        assert_eq!(e.dead_code(), Some((1, 2)));
        e.handle_key(Key::Esc);
        e.handle_key(Key::Enter);
        assert_eq!(e.take_picks(), [pick("fs", "堆", "地", true)]);
    }

    #[test]
    fn rescue_enter_sends_raw_code_and_leaving_clears_it() {
        for on in [false, true] {
            let mut e = rescue_engine(on);
            type_keys(&mut e, "as ");
            assert_eq!(e.handle_key(Key::Enter).commit, "as", "和其他鍵一樣照舊");
            assert!(e.take_picks().is_empty());
            let clear: [fn(&mut CinEngine); 2] = [|e| assert_eq!(e.flush(), ""), |e| e.reset()];
            for clear in clear {
                // 清單開著、只有紅字，兩種狀態都要清掉。
                for keys in [&[Key::Space][..], &[Key::Space, Key::Esc]] {
                    type_keys(&mut e, "as");
                    for &k in keys {
                        e.handle_key(k);
                    }
                    clear(&mut e);
                    assert_eq!((e.dead_code(), e.select_keys()), (None, "1xy".into()));
                    let r = type_keys(&mut e, "a");
                    assert_eq!(r.preedit, "甲");
                    assert!(r.candidates.is_empty());
                    assert_eq!(e.dead_code(), None);
                    e.reset();
                }
            }
        }
    }

    /// 游標在句中：選的字插在游標處。
    #[test]
    fn rescued_char_goes_to_the_cursor() {
        let mut e = rescue_engine(true);
        type_keys(&mut e, "s f ");
        e.handle_key(Key::Left);
        let r = type_keys(&mut e, "as ");
        assert_eq!((r.preedit.as_str(), r.cursor), ("人甲乙地", 3));
        let r = type_keys(&mut e, "4");
        assert_eq!((r.preedit.as_str(), r.cursor), ("人山地", 2));
    }

    // ---- 自動選字 ----

    fn prefer(e: &mut CinEngine, code: &str, text: &str) {
        e.set_preferred(Arc::new(Preferred::from([(code.into(), text.into())])));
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
    fn space_takes_preferred_and_order_stays() {
        for on in [false, true] {
            let mut e = CinEngine::new(toy()).buffered(on);
            prefer(&mut e, "ab", "菓");
            let r = type_keys(&mut e, "ab");
            assert_eq!(r.candidates, ["果", "菓"]);
            assert_eq!(e.default_candidate(), 1);
            let r = e.handle_key(Key::Space);
            assert_eq!(r.commit + &r.preedit, "菓");
            assert_eq!(e.default_candidate(), 0);
            e.reset();
            let r = type_keys(&mut e, "ab1");
            assert_eq!(r.commit + &r.preedit, "果", "選字鍵照候選順序");
            e.reset();
            // 常選字已不在該碼的候選中。
            prefer(&mut e, "ab", "東");
            type_keys(&mut e, "ab");
            assert_eq!(e.default_candidate(), 0);
        }
    }

    #[test]
    fn wildcard_and_reselect_keep_the_first() {
        let mut e = buffered();
        e.set_preferred(Arc::new(Preferred::from([
            ("a*".into(), "東".into()),
            ("ab".into(), "菓".into()),
        ])));
        type_keys(&mut e, "a*");
        assert_eq!(e.default_candidate(), 0);
        e.handle_key(Key::Esc);
        type_keys(&mut e, "ab ");
        assert_eq!(e.handle_key(Key::Down).candidates, ["果", "菓"]);
        assert_eq!(e.default_candidate(), 0);
        assert_eq!(e.handle_key(Key::Space).preedit, "果");
    }

    #[test]
    fn picks_are_reported_when_sent_directly() {
        let mut e = CinEngine::new(toy());
        type_keys(&mut e, "ab ab2");
        assert_eq!(
            e.take_picks(),
            [pick("ab", "果", "果", false), pick("ab", "菓", "果", true)]
        );
        // 萬用字元、Esc、Enter 送出原始碼都不計。
        type_keys(&mut e, "a*2ab");
        e.handle_key(Key::Esc);
        type_keys(&mut e, "ab");
        assert_eq!(e.handle_key(Key::Enter).commit, "ab");
        assert!(e.take_picks().is_empty());
    }

    #[test]
    fn buffered_picks_use_the_final_text() {
        let mut e = buffered();
        // 果（改選成菓）、木、標點、萬用字元查到的、還沒選字的碼。
        type_keys(&mut e, "ab ");
        keys(&mut e, &[Key::Down, Key::Select(1)]);
        type_keys(&mut e, "c ，a*2ab");
        assert!(e.take_picks().is_empty(), "送出才計");
        assert_eq!(e.handle_key(Key::Enter).commit, "菓木，果ab");
        let want = [pick("ab", "菓", "果", true), pick("c", "木", "木", false)];
        assert_eq!(e.take_picks(), want);
        // 失焦收尾也計；Esc 清掉的不計。
        type_keys(&mut e, "ab2c ab");
        assert_eq!(e.flush(), "菓木");
        assert_eq!(e.take_picks(), want);
        type_keys(&mut e, "ab2");
        e.handle_key(Key::Esc);
        assert!(e.take_picks().is_empty());
    }

    /// 學到的預設仍可做錯字修正（`Auto`），改回原字算 `Chosen`。
    #[test]
    fn learned_default_is_auto_and_original_is_chosen() {
        for (keys, how) in [("ab ", How::Auto), ("ab2", How::Auto), ("ab1", How::Chosen)] {
            let mut e = buffered();
            prefer(&mut e, "ab", "菓");
            type_keys(&mut e, keys);
            assert_eq!(e.buffer[0].how, how, "{keys}");
            assert_eq!(e.fix_slots().len(), usize::from(how == How::Auto));
        }
    }

    /// 錯字修正換過的字不計；復原後要計，但不算明確選的；修正後又改選的算明確選的。
    #[test]
    fn fixed_chars_are_not_picks() {
        let fix = |from: &str, to: &str| Fix {
            start: 0,
            from: from.into(),
            to: to.into(),
            source: super::super::FixSource::Local,
        };
        let fixed = || {
            let mut e = buffered();
            type_keys(&mut e, "ab1");
            assert_eq!(e.apply_fixes(&[fix("果", "菓")]).preedit, "菓");
            e
        };
        let mut e = fixed();
        e.handle_key(Key::Enter);
        assert!(e.take_picks().is_empty());

        let mut e = fixed();
        assert_eq!(e.revert_fixes(&[fix("菓", "果")]).preedit, "果");
        e.handle_key(Key::Enter);
        assert_eq!(e.take_picks(), [pick("ab", "果", "果", false)]);

        let mut e = fixed();
        keys(&mut e, &[Key::Down, Key::Select(1), Key::Enter]);
        assert_eq!(e.take_picks(), [pick("ab", "菓", "果", true)]);
    }
}
