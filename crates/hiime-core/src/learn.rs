//! 學習紀錄：記住使用者在什麼情境下接了什麼內容（點選的關聯詞或自己打的），用來當本機的關聯詞、
//! 放進 prompt 當範例。
//!
//! - 一筆紀錄是 `(prefix, text)`：`prefix` 是當時已輸入文字的結尾（最多 [`MAX_PREFIX_CHARS`] 字），
//!   `text` 是接下去的內容（最多 [`MAX_TEXT_CHARS`] 字；自行輸入的至少 [`MIN_TEXT_CHARS`] 字，點選的
//!   1 個字也算），另記點選、自行輸入的次數與最後使用時間。舊版還記了略過的次數，現在只讀不加。
//! - 查詢用 prefix 與目前已輸入結尾的最長共同後綴打分。
//! - 超過筆數上限或保留天數就淘汰。
//! - 另有統計（[`LearnStats`]），從上次清除起累計，和紀錄一起存檔。
//! - 錯字修正用的已知詞語（[`LearnStore::phrases`]）：讀檔時由被選取過或自己打過的紀錄建立，之後每次記錄
//!   點選／自行輸入只加入該筆的片段（不隨紀錄筆數變慢）；淘汰紀錄時不移除，清除時才清空。
//! - 常修正的錯字（[`LearnStore::record_fix`]）：一個詞組「再家→在家」（怎麼取見
//!   [`crate::correct::fix_phrase`]）與它自己的套用、拒絕次數。
//!   套用至少 [`MIN_FIX_ACCEPTS`] 次、套用多於拒絕，而且反方向的詞組沒有更多淨次數時才生效
//!   （[`LearnStore::habits`]）。最多 [`MAX_FIX_PHRASES`] 個，保留天數同紀錄。
//!   舊版的 `fix_pairs` 只記前後各一字，常切在詞中間，讀檔時略過、下次存檔就不再保留。
//! - 自動選字（[`LearnStore::record_picks`]）：每個「輸入法 id＋碼（讀音）」一組，記原預設與各字送出的次數。
//!   第一次明確選了非預設的字才建立，之後接受預設也計次。次數最多的非預設字滿 [`MIN_PICKS`] 次、而且多於
//!   原預設時取代預設（[`LearnStore::preferred`]），同次數取最近用的。任一字到 [`MAX_PICKS`] 次就整組減半，
//!   歸零的刪掉，沒有非預設字時整組刪掉，所以改回常用原預設後很快就換得回來。
//!   最多 [`MAX_PICK_GROUPS`] 組（丟最久沒用的），保留天數同紀錄。
//! - 存檔：設定檔旁的 `learning.bin`，內容是版本位元組 + 24 bytes nonce + XChaCha20-Poly1305
//!   加密的 JSON（`{entries, stats, fix_phrases, picks}`；舊版只有 entries 陣列，讀入時統計為 0；
//!   沒有 fix_phrases、picks 時當作沒有）。金鑰 32 bytes 存在 macOS Keychain；非 macOS 或拿不到金鑰時只放記憶體。
//!
//! 時間由呼叫端傳入（unix 秒），方便測試。字數一律以字元（char）計。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;

use crate::ai::trim_ellipsis;
use crate::correct::{FixHabits, Habit, PhraseSet, char_change};
use crate::engine::{Pick, Preferred};

pub const MAX_PREFIX_CHARS: usize = 12;
pub const MIN_TEXT_CHARS: usize = 2;
pub const MAX_TEXT_CHARS: usize = 30;
/// 查詢時 prefix 與已輸入結尾至少要有幾個字相同。
pub const MIN_COMMON_CHARS: usize = 2;
const FILE_VERSION: u8 = 1;
const NONCE_LEN: usize = 24;
/// 有異動後多久寫檔：存檔不走按鍵路徑，累積一段時間再寫。
const SAVE_DELAY: Duration = Duration::from_secs(30);
const DAY_SECS: u64 = 24 * 60 * 60;
/// 常修正的錯字最多記幾個詞組。
pub const MAX_FIX_PHRASES: usize = 1000;
/// 常修正的錯字至少套用幾次才生效。
pub const MIN_FIX_ACCEPTS: u32 = 2;
/// 非預設的字至少送出幾次才取代預設。
pub const MIN_PICKS: u32 = 3;
/// 一組中任一字到幾次就整組減半。
pub const MAX_PICKS: u32 = 10;
/// 自動選字最多記幾組。
pub const MAX_PICK_GROUPS: usize = 2000;

/// 一筆紀錄的來源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// 點選的關聯詞。
    Accepted,
    /// 自己打的內容。
    Typed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    prefix: String,
    text: String,
    accepted: u32,
    typed: u32,
    /// 舊版記錄的略過次數；現在不再增加，讀寫時保留，略過多於選用的紀錄仍不使用。
    rejected: u32,
    last_used: u64,
    /// 能否當雲端 profile 的範例：只要有一次在不可用雲端的 App 中記錄就是 `false`。
    /// 舊版檔案沒有這個欄位，來源不明，讀入時保守地當成 `false`。
    #[serde(default)]
    cloud_ok: bool,
}

impl Entry {
    fn positive(&self) -> u32 {
        self.accepted + self.typed
    }
}

/// 使用者改寫的詞組能不能用；可以時回傳改的是第幾個字，否則回傳原因。
pub fn check_phrase(from: &str, to: &str) -> Result<usize, String> {
    if from.chars().count() != to.chars().count() {
        return Err("兩邊字數要一樣".into());
    }
    let Some((at, _, _)) = char_change(from, to) else {
        return Err("兩邊要剛好差一個中文字；差更多字請用「新增規則」".into());
    };
    if from.chars().count() < 2 {
        return Err("至少要 2 個字；只有一個字會每次都改，真的要這樣請用「新增規則」".into());
    }
    Ok(at)
}

/// 常修正的錯字：詞組 `from` 被改成 `to` 的次數。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct FixPhrase {
    from: String,
    to: String,
    accepted: u32,
    rejected: u32,
    last_used: u64,
    /// 見 [`Habit::mark_only`]。
    mark_only: bool,
    /// 能否附給雲端 profile（同 [`Entry`] 的 `cloud_ok`）。
    cloud_ok: bool,
}

impl FixPhrase {
    fn net(&self) -> i64 {
        i64::from(self.accepted) - i64::from(self.rejected)
    }

    fn habit(&self) -> Habit {
        Habit {
            from: self.from.clone(),
            to: self.to.clone(),
            accepted: self.accepted,
            rejected: self.rejected,
            mark_only: self.mark_only,
            cloud_ok: self.cloud_ok,
        }
    }
}

/// 自動選字的一組：同一個碼（讀音）送出過的字。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct PickGroup {
    /// 原預設：沒有學習時的字。
    default: String,
    /// （字, 次數），最近用的在後；原預設也在內。
    counts: Vec<(String, u32)>,
    last_used: u64,
}

impl PickGroup {
    /// 取代原預設的字（見模組說明）。
    fn preferred(&self) -> Option<&str> {
        let count = |(_, n): &&(String, u32)| *n;
        let default = self.counts.iter().find(|(t, _)| *t == self.default);
        // 同次數時 max_by_key 取最後一個，也就是最近用的。
        let (text, n) = self
            .counts
            .iter()
            .filter(|(t, _)| *t != self.default)
            .max_by_key(count)?;
        (*n >= MIN_PICKS && *n > default.map_or(0, |(_, n)| *n)).then_some(text)
    }

    fn count(&mut self, text: &str) {
        let n = match self.counts.iter().position(|(t, _)| t == text) {
            Some(i) => self.counts.remove(i).1 + 1,
            None => 1,
        };
        self.counts.push((text.to_string(), n));
        if n >= MAX_PICKS {
            for (_, n) in &mut self.counts {
                *n /= 2;
            }
            self.counts.retain(|(_, n)| *n > 0);
        }
    }
}

/// 輸入法 id → 碼（讀音）→ 紀錄。
type PickGroups = HashMap<String, HashMap<String, PickGroup>>;

/// 查詢結果。
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub prefix: String,
    pub text: String,
    pub accepted: u32,
    pub typed: u32,
    pub rejected: u32,
    /// prefix 與已輸入結尾的共同後綴字數。
    pub common: usize,
    /// 排序用分數：共同後綴字數 × 次數 × 近期程度。
    pub score: f32,
    /// 能否當雲端 profile 的範例。
    pub cloud_ok: bool,
}

impl Hit {
    /// 正向次數多於略過次數：可以當範例與本機的關聯詞。
    pub fn is_positive(&self) -> bool {
        self.accepted + self.typed > self.rejected
    }
}

/// 學習統計，從上次清除學習紀錄起累計。只在學習開啟、不是排除的 App／欄位時累計。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LearnStats {
    /// 寫入紀錄的點選、自行輸入次數（累計數，紀錄淘汰後不會減少）。
    pub recorded_accepted: u64,
    pub recorded_typed: u64,
    /// 顯示過本機關聯詞的回合數，與其中點選了本機關聯詞的回合數（一回合點選多次算一次，以最後一次為準）。
    pub local_shown: u64,
    pub local_adopted: u64,
    /// 顯示過 AI 關聯詞的回合數，與其中點選了 AI 關聯詞的回合數。
    pub ai_shown: u64,
    pub ai_adopted: u64,
}

/// `learning.bin` 解密後的內容（讀檔用）。
#[derive(Deserialize)]
struct FileData {
    entries: Vec<Entry>,
    #[serde(default)]
    stats: LearnStats,
    #[serde(default)]
    fix_phrases: Vec<FixPhrase>,
    #[serde(default)]
    picks: PickGroups,
}

/// 存檔用：借用 store 的內容序列化，不複製紀錄（格式同 [`FileData`]）。
#[derive(Serialize)]
struct FileDataRef<'a> {
    entries: &'a [Entry],
    stats: &'a LearnStats,
    fix_phrases: &'a [FixPhrase],
    picks: &'a PickGroups,
}

/// 讀檔時接受新舊兩種格式：舊版只有 entries 陣列。
#[derive(Deserialize)]
#[serde(untagged)]
enum StoredData {
    Current(FileData),
    Legacy(Vec<Entry>),
}

pub struct LearnStore {
    entries: Vec<Entry>,
    stats: LearnStats,
    max_entries: usize,
    retention_days: u64,
    /// 存檔位置與金鑰；`None` 表示只放記憶體。
    disk: Option<(PathBuf, [u8; 32])>,
    dirty: bool,
    save_scheduled: bool,
    /// 錯字修正用的已知詞語（見模組說明）。
    phrases: PhraseSet,
    /// 常修正的錯字，與其中已生效的（每次異動後重建）。
    fix_phrases: Vec<FixPhrase>,
    habits: FixHabits,
    /// 見 [`LearnStore::clears`]。
    clears: u64,
    /// 自動選字的紀錄，與其中已取代預設的字（輸入法 id → 快照，每次異動後重建）。
    picks: PickGroups,
    preferred: HashMap<String, Arc<Preferred>>,
}

impl LearnStore {
    /// 只放記憶體、不寫檔的空紀錄（上限用預設值，之後由 [`LearnStore::set_limits`] 套用設定）。
    pub fn in_memory() -> Self {
        let p = crate::config::Privacy::default();
        Self {
            entries: Vec::new(),
            stats: LearnStats::default(),
            max_entries: p.learning_max_entries,
            retention_days: p.learning_retention_days,
            disk: None,
            dirty: false,
            save_scheduled: false,
            phrases: PhraseSet::default(),
            fix_phrases: Vec::new(),
            habits: FixHabits::default(),
            clears: 0,
            picks: PickGroups::new(),
            preferred: HashMap::new(),
        }
    }

    /// 讀取 `path` 的學習紀錄，金鑰取自 Keychain（第一次使用時產生）。
    /// 拿不到金鑰（非 macOS、使用者拒絕存取等）就只放記憶體；檔案解密失敗就從空的開始，下次存檔覆蓋。
    pub fn open(path: PathBuf) -> Self {
        Self::open_with_key(path, keychain_key())
    }

    fn open_with_key(path: PathBuf, key: Option<[u8; 32]>) -> Self {
        let mut s = Self::in_memory();
        let Some(key) = key else {
            return s;
        };
        if let Some(data) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| decrypt(&bytes, &key))
        {
            s.entries = data.entries;
            s.stats = data.stats;
            s.fix_phrases = data.fix_phrases;
            s.rebuild_habits();
            s.picks = data.picks;
            s.rebuild_preferred();
            s.dirty = s.normalize();
            for e in s.entries.iter().filter(|e| e.positive() > 0) {
                s.phrases.add(&e.text);
            }
        }
        s.disk = Some((path, key));
        s
    }

    /// 舊版存下的 text 可能以省略號開頭（模型輸出沒清乾淨）：去掉後和同 prefix、同 text 的紀錄合併
    /// （次數相加、取較新的使用時間、可上雲要兩筆都可以），去掉後不足 [`MIN_TEXT_CHARS`] 字的丟掉。
    /// 回傳是否有改動。
    fn normalize(&mut self) -> bool {
        let mut changed = false;
        let mut out: Vec<Entry> = Vec::with_capacity(self.entries.len());
        for mut e in std::mem::take(&mut self.entries) {
            let text = trim_ellipsis(&e.text);
            if text.len() != e.text.len() {
                changed = true;
                e.text = text.to_string();
                if e.text.chars().count() < MIN_TEXT_CHARS {
                    continue;
                }
            }
            match out
                .iter_mut()
                .find(|o| o.prefix == e.prefix && o.text == e.text)
            {
                Some(o) => {
                    o.accepted += e.accepted;
                    o.typed += e.typed;
                    o.rejected += e.rejected;
                    o.last_used = o.last_used.max(e.last_used);
                    o.cloud_ok &= e.cloud_ok;
                }
                None => out.push(e),
            }
        }
        self.entries = out;
        changed
    }

    /// 套用新的筆數上限與保留天數，立即淘汰超出的紀錄。
    pub fn set_limits(&mut self, max_entries: usize, retention_days: u64, now: u64) {
        self.max_entries = max_entries;
        self.retention_days = retention_days;
        self.prune(now);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn stats(&self) -> LearnStats {
        self.stats
    }

    /// 被選取過或自己打過的內容中的 2–4 字片段，錯字修正當已知詞語用。
    pub fn phrases(&self) -> &PhraseSet {
        &self.phrases
    }

    /// 已生效的常修正錯字（見模組說明）。
    pub fn habits(&self) -> &FixHabits {
        &self.habits
    }

    /// 記一次套用的修正，`phrase` 是 [`crate::correct::fix_phrase`] 取出的詞組（次數不看）。`cloud_ok`
    /// 為 `false`（在不可用雲端的 App 中記錄）時，這個詞組之後一直不附給雲端 profile。
    pub fn record_fix(&mut self, phrase: &Habit, cloud_ok: bool, now: u64) {
        let known = self
            .fix_phrases
            .iter()
            .position(|p| p.from == phrase.from && p.to == phrase.to);
        let i = known.unwrap_or_else(|| {
            self.fix_phrases.push(FixPhrase {
                from: phrase.from.clone(),
                to: phrase.to.clone(),
                accepted: 0,
                rejected: 0,
                last_used: now,
                mark_only: phrase.mark_only,
                cloud_ok,
            });
            self.fix_phrases.len() - 1
        });
        let p = &mut self.fix_phrases[i];
        p.accepted += 1;
        p.last_used = now;
        p.mark_only &= phrase.mark_only;
        p.cloud_ok &= cloud_ok;
        self.dirty = true;
        self.prune(now);
        self.rebuild_habits();
    }

    /// 提示了（或自動改了）句子 `from` → `to` 卻沒有採用：符合的詞組各記一次拒絕，沒記過的不管。
    pub fn reject_fix(&mut self, from: &str, to: &str, phrases: &PhraseSet, now: u64) {
        let Some((at, _, b)) = char_change(from, to) else {
            return;
        };
        let chars: Vec<char> = from.chars().collect();
        for p in &mut self.fix_phrases {
            if p.habit().covers(&chars, at, b, phrases) {
                p.rejected += 1;
                p.last_used = now;
                self.dirty = true;
            }
        }
        self.rebuild_habits();
    }

    /// 刪掉一個常修正的詞組並立即存檔；沒有時什麼都不做。
    pub fn remove_fix(&mut self, from: &str, to: &str) -> Result<(), String> {
        let before = self.fix_phrases.len();
        self.fix_phrases.retain(|p| p.from != from || p.to != to);
        if self.fix_phrases.len() == before {
            return Ok(());
        }
        self.dirty = true;
        self.rebuild_habits();
        self.save()
    }

    /// 使用者改寫一個常修正的詞組並立即存檔，次數保留；和已有的詞組相同時合併。沒有這個詞組時（剛過期或
    /// 被清除）什麼都不做。
    pub fn edit_fix(&mut self, old: (&str, &str), new: (&str, &str)) -> Result<(), String> {
        let at = check_phrase(new.0, new.1)?;
        if old == new {
            return Ok(());
        }
        let found = |p: &FixPhrase, (from, to): (&str, &str)| p.from == from && p.to == to;
        let Some(i) = self.fix_phrases.iter().position(|p| found(p, old)) else {
            return Ok(());
        };
        let mut p = self.fix_phrases.remove(i);
        (p.from, p.to) = (new.0.to_string(), new.1.to_string());
        // 使用者在改的字後面補了字，就不再是句尾的詞組。
        p.mark_only &= at + 1 == new.0.chars().count();
        if let Some(q) = self.fix_phrases.iter_mut().find(|q| found(q, new)) {
            q.accepted += p.accepted;
            q.rejected += p.rejected;
            q.last_used = q.last_used.max(p.last_used);
            q.mark_only &= p.mark_only;
            q.cloud_ok &= p.cloud_ok;
        } else {
            self.fix_phrases.push(p);
        }
        self.dirty = true;
        self.rebuild_habits();
        self.save()
    }

    fn rebuild_habits(&mut self) {
        let mut habits = FixHabits::default();
        for p in &self.fix_phrases {
            if p.accepted < MIN_FIX_ACCEPTS || p.net() <= 0 {
                continue;
            }
            // 兩個方向都學過時只留淨次數較多的，避免互相改來改去。
            let reverse = self
                .fix_phrases
                .iter()
                .find(|q| q.from == p.to && q.to == p.from)
                .map_or(i64::MIN, FixPhrase::net);
            if reverse < p.net() {
                habits.insert(p.habit());
            }
        }
        self.habits = habits;
    }

    /// 清除過幾次。背景斷詞開始前後不同，表示中間清除過，結果不該再寫入。
    pub fn clears(&self) -> u64 {
        self.clears
    }

    /// 記一次送出的字（詞）（見模組說明）；`ime` 是輸入法 id，不同字根表分開記。
    pub fn record_picks(&mut self, ime: &str, picks: &[Pick], now: u64) {
        let mut changed = false;
        for p in picks {
            let known = self.picks.get(ime).is_some_and(|g| g.contains_key(&p.key));
            if !known && (!p.explicit || p.text == p.default) {
                continue;
            }
            let groups = self.picks.entry(ime.to_string()).or_default();
            let group = groups.entry(p.key.clone()).or_insert_with(|| PickGroup {
                default: String::new(),
                counts: Vec::new(),
                last_used: now,
            });
            // 換了字根表檔案或詞語檔後原預設可能不同，以現在的為準。
            group.default.clone_from(&p.default);
            group.count(&p.text);
            group.last_used = now;
            if group.counts.iter().all(|(t, _)| *t == group.default) {
                groups.remove(&p.key);
            }
            changed = true;
        }
        if changed {
            self.dirty = true;
            self.prune(now);
            self.rebuild_preferred();
        }
    }

    /// `ime` 已取代預設的常選字。快照只在紀錄異動時重建，這裡只複製 `Arc`。
    pub fn preferred(&self, ime: &str) -> Arc<Preferred> {
        self.preferred.get(ime).cloned().unwrap_or_default()
    }

    fn rebuild_preferred(&mut self) {
        self.preferred = self
            .picks
            .iter()
            .map(|(ime, groups)| {
                let preferred = groups
                    .iter()
                    .filter_map(|(key, g)| Some((key.clone(), g.preferred()?.to_string())))
                    .collect();
                (ime.clone(), Arc::new(preferred))
            })
            .collect();
    }

    /// 記一個回合的統計：回合中顯示過本機／AI 的關聯詞，以及最後點選的來源
    /// （`Some(true)` 本機、`Some(false)` AI、`None` 沒有點選）。
    pub fn count_round(&mut self, local_shown: bool, ai_shown: bool, adopted_local: Option<bool>) {
        let s = &mut self.stats;
        s.local_shown += u64::from(local_shown);
        s.ai_shown += u64::from(ai_shown);
        match adopted_local {
            Some(true) => s.local_adopted += 1,
            Some(false) => s.ai_adopted += 1,
            None => {}
        }
        self.dirty = true;
    }

    /// 記錄一筆訊號。`prefix` 取結尾 [`MAX_PREFIX_CHARS`] 字、`text` 去掉開頭的省略號後取開頭
    /// [`MAX_TEXT_CHARS`] 字；
    /// prefix 不足 [`MIN_COMMON_CHARS`] 字（查不到）或 text 太短（自行輸入的不足 [`MIN_TEXT_CHARS`] 字、
    /// 點選的是空的）時忽略。
    /// `cloud_ok` 為 `false`（在不可用雲端的 App 中記錄）時，這筆之後一直不能當雲端範例。
    pub fn record(&mut self, prefix: &str, text: &str, signal: Signal, cloud_ok: bool, now: u64) {
        let prefix = tail(prefix, MAX_PREFIX_CHARS);
        let text = clip(trim_ellipsis(text));
        let min = match signal {
            Signal::Accepted => 1,
            Signal::Typed => MIN_TEXT_CHARS,
        };
        if prefix.chars().count() < MIN_COMMON_CHARS || text.chars().count() < min {
            return;
        }
        let i = match self
            .entries
            .iter()
            .position(|e| e.prefix == prefix && e.text == text)
        {
            Some(i) => i,
            None => {
                self.entries.push(Entry {
                    prefix: prefix.to_string(),
                    text: text.to_string(),
                    accepted: 0,
                    typed: 0,
                    rejected: 0,
                    last_used: now,
                    cloud_ok,
                });
                self.entries.len() - 1
            }
        };
        let e = &mut self.entries[i];
        match signal {
            Signal::Accepted => {
                e.accepted += 1;
                self.stats.recorded_accepted += 1;
            }
            Signal::Typed => {
                e.typed += 1;
                self.stats.recorded_typed += 1;
            }
        }
        self.phrases.add(text);
        e.last_used = now;
        e.cloud_ok &= cloud_ok;
        self.dirty = true;
        self.prune(now);
    }

    /// 和已輸入結尾 `typed` 相關的紀錄，分數高的在前。共同後綴至少 [`MIN_COMMON_CHARS`] 字。
    pub fn lookup(&self, typed: &str, now: u64) -> Vec<Hit> {
        let typed: Vec<char> = typed.chars().collect();
        let mut hits: Vec<Hit> = self
            .entries
            .iter()
            .filter_map(|e| {
                let common = common_suffix(&e.prefix, &typed);
                if common < MIN_COMMON_CHARS {
                    return None;
                }
                let days = now.saturating_sub(e.last_used) as f32 / DAY_SECS as f32;
                let recency = 1.0 / (1.0 + days / 30.0);
                Some(Hit {
                    prefix: e.prefix.clone(),
                    text: e.text.clone(),
                    accepted: e.accepted,
                    typed: e.typed,
                    rejected: e.rejected,
                    common,
                    score: common as f32 * (1 + e.positive()) as f32 * recency,
                    cloud_ok: e.cloud_ok,
                })
            })
            .collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits
    }

    /// 清除所有紀錄與統計並立即存檔。
    pub fn clear(&mut self) -> Result<(), String> {
        self.entries.clear();
        self.stats = LearnStats::default();
        self.phrases = PhraseSet::default();
        self.fix_phrases.clear();
        self.habits = FixHabits::default();
        self.clears += 1;
        self.picks.clear();
        self.preferred.clear();
        self.dirty = true;
        self.save()
    }

    /// 立即存檔（設定存檔、清除時用）；只放記憶體時什麼都不做。
    /// 先寫到暫存檔再改名，寫到一半中斷也不會留下壞檔。
    pub fn save(&mut self) -> Result<(), String> {
        let Some((path, key)) = &self.disk else {
            return Ok(());
        };
        let bytes = encrypt(
            &self.entries,
            &self.stats,
            &self.fix_phrases,
            &self.picks,
            key,
        )?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        self.dirty = false;
        Ok(())
    }

    /// 丟掉超過保留天數的紀錄；超過筆數上限時，丟掉正向次數最少、最久沒用的。
    fn prune(&mut self, now: u64) {
        let before = self.entries.len();
        let keep_after = now.saturating_sub(self.retention_days.saturating_mul(DAY_SECS));
        self.entries.retain(|e| e.last_used >= keep_after);
        if self.entries.len() > self.max_entries {
            self.entries.sort_by(|a, b| {
                let net = |e: &Entry| i64::from(e.positive()) - i64::from(e.rejected);
                net(b).cmp(&net(a)).then(b.last_used.cmp(&a.last_used))
            });
            self.entries.truncate(self.max_entries);
        }
        let pairs_before = self.fix_phrases.len();
        self.fix_phrases.retain(|p| p.last_used >= keep_after);
        if self.fix_phrases.len() > MAX_FIX_PHRASES {
            self.fix_phrases
                .sort_by(|a, b| b.net().cmp(&a.net()).then(b.last_used.cmp(&a.last_used)));
            self.fix_phrases.truncate(MAX_FIX_PHRASES);
        }
        if self.entries.len() != before || self.fix_phrases.len() != pairs_before {
            self.dirty = true;
            self.rebuild_habits();
        }
        if self.prune_picks(keep_after) {
            self.dirty = true;
            self.rebuild_preferred();
        }
    }

    /// 自動選字：丟掉 `keep_after` 之前的組，超過 [`MAX_PICK_GROUPS`] 時丟最久沒用的。回傳是否有丟。
    fn prune_picks(&mut self, keep_after: u64) -> bool {
        let count = |picks: &PickGroups| picks.values().map(HashMap::len).sum::<usize>();
        let before = count(&self.picks);
        for groups in self.picks.values_mut() {
            groups.retain(|_, g| g.last_used >= keep_after);
        }
        let excess = count(&self.picks).saturating_sub(MAX_PICK_GROUPS);
        if excess > 0 {
            let mut oldest: Vec<(u64, String, String)> = Vec::new();
            for (ime, groups) in &self.picks {
                oldest.extend(
                    groups
                        .iter()
                        .map(|(key, g)| (g.last_used, ime.clone(), key.clone())),
                );
            }
            oldest.sort();
            for (_, ime, key) in oldest.into_iter().take(excess) {
                if let Some(groups) = self.picks.get_mut(&ime) {
                    groups.remove(&key);
                }
            }
        }
        count(&self.picks) != before
    }
}

/// 有異動時，在 `runtime` 上延遲 [`SAVE_DELAY`] 後於 `spawn_blocking` 存檔；已排程或沒有異動時不重複排程。
/// 存檔失敗時保留異動標記，下次記錄時再排程。
pub fn save_later(store: &Arc<Mutex<LearnStore>>, runtime: &Handle) {
    {
        let mut s = store.lock().unwrap();
        if !s.dirty || s.save_scheduled || s.disk.is_none() {
            return;
        }
        s.save_scheduled = true;
    }
    let store = store.clone();
    runtime.spawn(async move {
        tokio::time::sleep(SAVE_DELAY).await;
        let _ = tokio::task::spawn_blocking(move || {
            let mut s = store.lock().unwrap();
            s.save_scheduled = false;
            // 失敗時 dirty 仍為 true，下次記錄會再排程；沒有可回報的對象，所以不處理錯誤。
            let _ = s.save();
        })
        .await;
    });
}

/// 學習紀錄的文字上限：取開頭 [`MAX_TEXT_CHARS`] 字。
pub fn clip(text: &str) -> &str {
    match text.char_indices().nth(MAX_TEXT_CHARS) {
        Some((i, _)) => &text[..i],
        None => text,
    }
}

/// 結尾最多 `n` 個字。
pub fn tail(text: &str, n: usize) -> &str {
    let count = text.chars().count();
    match text.char_indices().nth(count.saturating_sub(n)) {
        Some((i, _)) => &text[i..],
        None => text,
    }
}

fn common_suffix(prefix: &str, typed: &[char]) -> usize {
    prefix
        .chars()
        .rev()
        .zip(typed.iter().rev())
        .take_while(|(a, b)| a == *b)
        .count()
}

fn encrypt(
    entries: &[Entry],
    stats: &LearnStats,
    fix_phrases: &[FixPhrase],
    picks: &PickGroups,
    key: &[u8; 32],
) -> Result<Vec<u8>, String> {
    let data = FileDataRef {
        entries,
        stats,
        fix_phrases,
        picks,
    };
    let json = serde_json::to_vec(&data).map_err(|e| e.to_string())?;
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
    let cipher = XChaCha20Poly1305::new(&Key::from(*key));
    let sealed = cipher
        .encrypt(&XNonce::from(nonce), json.as_slice())
        .map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(1 + NONCE_LEN + sealed.len());
    out.push(FILE_VERSION);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

fn decrypt(bytes: &[u8], key: &[u8; 32]) -> Option<FileData> {
    if bytes.len() < 1 + NONCE_LEN || bytes[0] != FILE_VERSION {
        return None;
    }
    let nonce = XNonce::try_from(&bytes[1..1 + NONCE_LEN]).ok()?;
    let cipher = XChaCha20Poly1305::new(&Key::from(*key));
    let json = cipher.decrypt(&nonce, &bytes[1 + NONCE_LEN..]).ok()?;
    match serde_json::from_slice(&json).ok()? {
        StoredData::Current(data) => Some(data),
        StoredData::Legacy(entries) => Some(FileData {
            entries,
            stats: LearnStats::default(),
            fix_phrases: Vec::new(),
            picks: PickGroups::new(),
        }),
    }
}

const KEYCHAIN_SERVICE: &str = "HiIme Learning Key";
const KEYCHAIN_ACCOUNT: &str = "hiime";

/// 從 Keychain 取得學習紀錄的金鑰；項目不存在時產生新的並寫入。
/// 其他錯誤（使用者拒絕、Keychain 鎖住、長度不對）回傳 `None`，只放記憶體：
/// 這時重新產生會讓既有的 `learning.bin` 再也解不開。
#[cfg(target_os = "macos")]
fn keychain_key() -> Option<[u8; 32]> {
    use security_framework::passwords::{get_generic_password, set_generic_password};
    /// errSecItemNotFound
    const NOT_FOUND: i32 = -25300;
    match get_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT) {
        Ok(bytes) => bytes.try_into().ok(),
        Err(e) if e.code() == NOT_FOUND => {
            let mut key = [0u8; 32];
            getrandom::fill(&mut key).ok()?;
            set_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT, &key).ok()?;
            Some(key)
        }
        Err(_) => None,
    }
}

#[cfg(not(target_os = "macos"))]
fn keychain_key() -> Option<[u8; 32]> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];
    const NOW: u64 = 1_800_000_000;

    fn temp_path(test: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("hiime-learn-{test}-{}", std::process::id()))
            .join("learning.bin")
    }

    #[test]
    fn records_and_looks_up_by_suffix() {
        let mut s = LearnStore::in_memory();
        s.record("今天天氣很好，", "我們去公園", Signal::Accepted, true, NOW);
        s.record("今天天氣很好，", "我們去公園", Signal::Typed, true, NOW);
        s.record("晚餐要吃", "牛肉麵", Signal::Typed, true, NOW);
        assert_eq!(s.len(), 2);
        let hits = s.lookup("昨天說天氣很好，", NOW);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "我們去公園");
        assert_eq!((hits[0].accepted, hits[0].typed), (1, 1));
        assert_eq!(hits[0].common, 5);
        // 只有 1 個字相同不算。
        assert!(s.lookup("好，", NOW).len() == 1 && s.lookup("，", NOW).is_empty());
    }

    #[test]
    fn longer_suffix_and_more_uses_score_higher() {
        let mut s = LearnStore::in_memory();
        s.record("天氣很好", "出去玩", Signal::Typed, true, NOW);
        s.record("今天天氣很好", "去公園", Signal::Typed, true, NOW);
        let hits = s.lookup("今天天氣很好", NOW);
        assert_eq!(hits[0].text, "去公園");
        s.record("天氣很好", "出去玩", Signal::Accepted, true, NOW);
        s.record("天氣很好", "出去玩", Signal::Accepted, true, NOW);
        assert_eq!(s.lookup("今天天氣很好", NOW)[0].text, "出去玩");
        // 很久沒用的分數較低。
        let old = s.lookup("今天天氣很好", NOW + 365 * DAY_SECS)[0].score;
        assert!(old < s.lookup("今天天氣很好", NOW)[0].score);
    }

    #[test]
    fn removed_fix_stays_removed_after_reload() {
        let path = temp_path("remove-fix");
        let mut s = LearnStore::open_with_key(path.clone(), Some(KEY));
        learn(&mut s, "再家", "在家", 3);
        learn(&mut s, "跑的快", "跑得快", 3);
        s.remove_fix("再家", "在家").unwrap();
        let back = LearnStore::open_with_key(path.clone(), Some(KEY));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        for s in [&s, &back] {
            assert!(!s.habits().is_active("再", "在"));
            assert!(s.habits().is_active("的", "得"), "其他的留著");
        }
    }

    #[test]
    fn clips_prefix_and_text_and_ignores_short() {
        let mut s = LearnStore::in_memory();
        s.record(
            "一二三四五六七八九十甲乙丙丁",
            &"字".repeat(40),
            Signal::Typed,
            true,
            NOW,
        );
        assert_eq!(s.entries[0].prefix, "三四五六七八九十甲乙丙丁");
        assert_eq!(s.entries[0].text.chars().count(), MAX_TEXT_CHARS);
        s.record("一", "好的", Signal::Typed, true, NOW);
        s.record("天氣", "好", Signal::Typed, true, NOW);
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn evicts_over_capacity_and_retention() {
        let mut s = LearnStore::in_memory();
        s.set_limits(2, 90, NOW);
        s.record("甲乙", "常用的", Signal::Accepted, true, NOW);
        s.record("甲乙", "常用的", Signal::Accepted, true, NOW);
        s.record("丙丁", "舊的", Signal::Typed, true, NOW + 1);
        s.record("戊己", "新的", Signal::Typed, true, NOW + 2);
        let texts: Vec<_> = s.entries.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["常用的", "新的"]);
        // 超過保留天數的紀錄在下次記錄或套用上限時淘汰。
        s.set_limits(2, 90, NOW + 91 * DAY_SECS);
        assert!(s.is_empty());
    }

    #[test]
    fn encrypted_round_trip() {
        let path = temp_path("round-trip");
        let mut s = LearnStore::open_with_key(path.clone(), Some(KEY));
        s.record("今天天氣", "很好", Signal::Accepted, true, NOW);
        s.save().unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert_eq!(raw[0], FILE_VERSION);
        assert!(!String::from_utf8_lossy(&raw).contains("很好"));
        let back = LearnStore::open_with_key(path.clone(), Some(KEY));
        assert_eq!(back.entries, s.entries);
        // 金鑰不對就從空的開始。
        assert!(LearnStore::open_with_key(path.clone(), Some([8; 32])).is_empty());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn corrupt_file_starts_empty_and_is_overwritten() {
        let path = temp_path("corrupt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"not encrypted").unwrap();
        let mut s = LearnStore::open_with_key(path.clone(), Some(KEY));
        assert!(s.is_empty());
        s.record("今天天氣", "很好", Signal::Typed, true, NOW);
        s.save().unwrap();
        assert_eq!(LearnStore::open_with_key(path.clone(), Some(KEY)).len(), 1);
        s.clear().unwrap();
        assert!(LearnStore::open_with_key(path.clone(), Some(KEY)).is_empty());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn without_key_stays_in_memory() {
        let path = temp_path("no-key");
        let mut s = LearnStore::open_with_key(path.clone(), None);
        s.record("今天天氣", "很好", Signal::Typed, true, NOW);
        s.save().unwrap();
        assert!(!path.exists());
    }

    #[tokio::test(start_paused = true)]
    async fn save_later_writes_after_delay() {
        let path = temp_path("later");
        let store = Arc::new(Mutex::new(LearnStore::open_with_key(
            path.clone(),
            Some(KEY),
        )));
        store
            .lock()
            .unwrap()
            .record("今天天氣", "很好", Signal::Typed, true, NOW);
        save_later(&store, &Handle::current());
        save_later(&store, &Handle::current());
        tokio::time::sleep(SAVE_DELAY / 2).await;
        assert!(!path.exists());
        tokio::time::sleep(SAVE_DELAY).await;
        // spawn_blocking 在另一條執行緒，等它跑完。
        for _ in 0..100 {
            if !store.lock().unwrap().save_scheduled {
                break;
            }
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(path.exists());
        assert!(!store.lock().unwrap().dirty);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn cloud_flag_sticks_once_false() {
        let mut s = LearnStore::in_memory();
        s.record("天氣很好", "出去玩", Signal::Typed, true, NOW);
        assert!(s.lookup("天氣很好", NOW)[0].cloud_ok);
        s.record("天氣很好", "出去玩", Signal::Typed, false, NOW);
        s.record("天氣很好", "出去玩", Signal::Typed, true, NOW);
        assert!(!s.lookup("天氣很好", NOW)[0].cloud_ok);
    }

    #[test]
    fn old_format_without_cloud_flag_is_read_as_not_cloud_ok() {
        let json = r#"[{"prefix":"天氣很好","text":"出去玩","accepted":1,"typed":0,"rejected":0,"last_used":1800000000}]"#;
        let entries: Vec<Entry> = serde_json::from_str(json).unwrap();
        assert!(!entries[0].cloud_ok);
        // 經加密檔讀回也一樣。
        let path = temp_path("old-format");
        write_encrypted(&path, json);
        let s = LearnStore::open_with_key(path.clone(), Some(KEY));
        let hits = s.lookup("天氣很好", NOW);
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].cloud_ok);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// 把 `json` 用測試金鑰加密寫成 `learning.bin`（模擬舊版檔案）。
    fn write_encrypted(path: &std::path::Path, json: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let cipher = XChaCha20Poly1305::new(&Key::from(KEY));
        let nonce = [1u8; NONCE_LEN];
        let sealed = cipher
            .encrypt(&XNonce::from(nonce), json.as_bytes())
            .unwrap();
        let mut bytes = vec![FILE_VERSION];
        bytes.extend_from_slice(&nonce);
        bytes.extend_from_slice(&sealed);
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn record_counts_signals_in_stats() {
        let mut s = LearnStore::in_memory();
        s.record("今天天氣", "很好", Signal::Accepted, true, NOW);
        s.record("今天天氣", "很好", Signal::Accepted, true, NOW);
        s.record("今天天氣", "不錯", Signal::Typed, true, NOW);
        // 自行輸入的太短，沒有寫入，不算；點選的 1 個字也算。
        s.record("今天天氣", "好", Signal::Typed, true, NOW);
        assert_eq!(s.len(), 2);
        s.record("今天天氣", "好", Signal::Accepted, true, NOW);
        assert_eq!(s.len(), 3);
        let st = s.stats();
        assert_eq!((st.recorded_accepted, st.recorded_typed), (3, 1));
        s.count_round(true, true, Some(true));
        s.count_round(false, true, Some(false));
        s.count_round(true, false, None);
        let st = s.stats();
        assert_eq!((st.local_shown, st.local_adopted), (2, 1));
        assert_eq!((st.ai_shown, st.ai_adopted), (2, 1));
    }

    #[test]
    fn clear_resets_stats() {
        let mut s = LearnStore::in_memory();
        s.record("今天天氣", "很好", Signal::Accepted, true, NOW);
        s.count_round(true, false, Some(true));
        s.clear().unwrap();
        assert_eq!(s.stats(), LearnStats::default());
    }

    #[test]
    fn stats_round_trip_through_file() {
        let path = temp_path("stats");
        let mut s = LearnStore::open_with_key(path.clone(), Some(KEY));
        s.record("今天天氣", "很好", Signal::Typed, true, NOW);
        s.count_round(true, true, Some(false));
        s.save().unwrap();
        let back = LearnStore::open_with_key(path.clone(), Some(KEY));
        assert_eq!(back.stats(), s.stats());
        assert_eq!(back.stats().ai_adopted, 1);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn old_format_without_stats_reads_zero_stats() {
        let entry = r#"{"prefix":"天氣很好","text":"出去玩","accepted":1,"typed":0,"rejected":0,"last_used":1800000000,"cloud_ok":true}"#;
        // 舊版的 entries 陣列，以及沒有 stats 欄位的物件。
        for (test, json) in [
            ("old-array", format!("[{entry}]")),
            ("old-object", format!(r#"{{"entries":[{entry}]}}"#)),
        ] {
            let path = temp_path(test);
            write_encrypted(&path, &json);
            let s = LearnStore::open_with_key(path.clone(), Some(KEY));
            assert_eq!(s.len(), 1, "{test}");
            assert_eq!(s.stats(), LearnStats::default(), "{test}");
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    /// 舊版檔案中略過的次數（紀錄與統計）照樣讀得進來：紀錄留著，但略過多於選用的不使用，
    /// 只略過的內容不當已知詞語；存檔再讀回仍保留。
    #[test]
    fn old_rejected_counts_are_kept_but_not_used() {
        let entry = |text: &str, accepted: u32, rejected: u32| {
            format!(
                r#"{{"prefix":"天氣很好","text":"{text}","accepted":{accepted},"typed":0,"rejected":{rejected},"last_used":{NOW},"cloud_ok":true}}"#
            )
        };
        let path = temp_path("old-rejected");
        write_encrypted(
            &path,
            &format!(
                r#"{{"entries":[{},{}],"stats":{{"recorded_accepted":3,"recorded_rejected":9}}}}"#,
                entry("出去玩", 3, 1),
                entry("去公園", 0, 8)
            ),
        );
        let mut s = LearnStore::open_with_key(path.clone(), Some(KEY));
        assert_eq!(s.stats().recorded_accepted, 3);
        assert!(s.phrases().contains("出去") && !s.phrases().contains("公園"));
        s.record("天氣很好", "爬山", Signal::Accepted, true, NOW);
        s.save().unwrap();
        let back = LearnStore::open_with_key(path.clone(), Some(KEY));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        let mut hits: Vec<_> = back
            .lookup("天氣很好", NOW)
            .into_iter()
            .map(|h| (h.text.clone(), h.rejected, h.is_positive()))
            .collect();
        hits.sort();
        assert_eq!(
            hits,
            [
                ("出去玩".to_string(), 1, true),
                ("去公園".to_string(), 8, false),
                ("爬山".to_string(), 0, true),
            ]
        );
    }

    #[test]
    fn phrases_follow_records() {
        let mut s = LearnStore::in_memory();
        s.record("今天天氣", "很好", Signal::Typed, true, 1_000);
        assert!(s.phrases().contains("很好"));
        s.clear().unwrap();
        assert!(!s.phrases().contains("很好"));

        // 讀檔時由紀錄建立。
        let path = temp_path("phrases");
        let mut s = LearnStore::open_with_key(path.clone(), Some(KEY));
        s.record("今天天氣", "很好", Signal::Accepted, true, 1_000);
        s.save().unwrap();
        assert!(
            LearnStore::open_with_key(path.clone(), Some(KEY))
                .phrases()
                .contains("很好")
        );
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn record_trims_leading_ellipsis() {
        let mut s = LearnStore::in_memory();
        s.record("想像力比", "…知識更重要", Signal::Accepted, true, NOW);
        s.record("想像力比", "……", Signal::Accepted, true, NOW);
        let hits = s.lookup("想像力比", NOW);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "知識更重要");
    }

    #[test]
    fn normalize_merges_entries_with_leading_ellipsis() {
        let entry = |text: &str, accepted, typed, last_used, cloud_ok| Entry {
            prefix: "想像力比".into(),
            text: text.into(),
            accepted,
            typed,
            rejected: 0,
            last_used,
            cloud_ok,
        };
        let mut s = LearnStore::in_memory();
        s.entries = vec![
            entry("知識更重要", 1, 0, NOW - 10, true),
            entry("…知識更重要", 2, 1, NOW, false),
            entry("...", 1, 0, NOW, true),
            entry("別的", 1, 0, NOW, true),
        ];
        assert!(s.normalize());
        assert_eq!(
            s.entries,
            [
                entry("知識更重要", 3, 1, NOW, false),
                entry("別的", 1, 0, NOW, true)
            ]
        );
        assert!(!s.normalize(), "已經乾淨就不算改動");
    }

    fn active(s: &LearnStore, from: &str, to: &str) -> bool {
        s.habits().is_active(from, to)
    }

    fn phrase(from: &str, to: &str) -> Habit {
        Habit {
            from: from.into(),
            to: to.into(),
            ..Default::default()
        }
    }

    fn learn(s: &mut LearnStore, from: &str, to: &str, n: usize) {
        for _ in 0..n {
            s.record_fix(&phrase(from, to), true, NOW);
        }
    }

    #[test]
    fn fix_phrases_become_active_after_two_accepts() {
        let mut s = LearnStore::in_memory();
        learn(&mut s, "再家", "在家", 1);
        learn(&mut s, "再學校", "在學校", 1);
        assert!(!active(&s, "再", "在"), "不同詞組分開算，各一次還不算");
        learn(&mut s, "再家", "在家", 1);
        assert_eq!(s.habits().all().len(), 1);
        // 拒絕只算在句子裡有的詞組，多到不再少於套用就失效。
        s.reject_fix("我再學校", "我在學校", &PhraseSet::default(), NOW);
        s.reject_fix("我再家裡", "我在家裡", &PhraseSet::default(), NOW);
        assert_eq!(s.habits().all()[0].rejected, 1);
        s.reject_fix("我再家裡", "我在家裡", &PhraseSet::default(), NOW);
        assert!(!active(&s, "再", "在"));
        s.reject_fix("他得", "他的", &PhraseSet::default(), NOW);
        assert_eq!(s.fix_phrases.len(), 2, "沒記過的拒絕不新增");
    }

    #[test]
    fn edited_phrase_keeps_counts_and_merges() {
        let mut s = LearnStore::in_memory();
        learn(&mut s, "我再家", "我在家", 3);
        learn(&mut s, "再家", "在家", 2);
        s.edit_fix(("我再家", "我在家"), ("他再家", "他在家"))
            .unwrap();
        assert_eq!(s.habits().all()[0].from, "他再家");
        assert_eq!(s.habits().all()[0].accepted, 3);
        s.edit_fix(("他再家", "他在家"), ("再家", "在家")).unwrap();
        assert_eq!(s.habits().all().len(), 1);
        assert_eq!(s.habits().all()[0].accepted, 5);
        for (from, to) in [
            ("再家", "在家裡"),
            ("再家", "再家"),
            ("再加", "在家"),
            ("再", "在"),
        ] {
            assert!(
                s.edit_fix(("再家", "在家"), (from, to)).is_err(),
                "{from}→{to}"
            );
        }
        s.edit_fix(("沒有", "有沒"), ("再說", "在說")).unwrap();
        assert_eq!(s.fix_phrases.len(), 1, "沒有的不新增");
        // 句尾的詞組補上後面的字，就可以直接改。
        let end = Habit {
            mark_only: true,
            ..phrase("明天在", "明天再")
        };
        for _ in 0..3 {
            s.record_fix(&end, true, NOW);
        }
        s.edit_fix(("明天在", "明天再"), ("明天在說", "明天再說"))
            .unwrap();
        assert!(
            s.habits()
                .all()
                .iter()
                .any(|h| h.to == "明天再說" && h.is_proven())
        );
    }

    #[test]
    fn fix_phrase_flags_combine() {
        let mut s = LearnStore::in_memory();
        let end = Habit {
            mark_only: true,
            ..phrase("明天在", "明天再")
        };
        s.record_fix(&end, true, NOW);
        s.record_fix(&end, false, NOW);
        s.record_fix(&end, true, NOW);
        let h = s.habits().all()[0].clone();
        assert!(!h.cloud_ok, "一次不能上雲就一直不能");
        assert!(h.mark_only && !h.is_proven());
    }

    #[test]
    fn reverse_phrase_with_more_net_wins() {
        let mut s = LearnStore::in_memory();
        learn(&mut s, "再說", "在說", 2);
        learn(&mut s, "在說", "再說", 3);
        assert!(active(&s, "在", "再") && !active(&s, "再", "在"));
    }

    #[test]
    fn fix_phrases_round_trip_clear_and_old_files() {
        let path = temp_path("fix-phrases");
        let mut s = LearnStore::open_with_key(path.clone(), Some(KEY));
        learn(&mut s, "再家", "在家", 2);
        s.save().unwrap();
        let mut back = LearnStore::open_with_key(path.clone(), Some(KEY));
        assert_eq!(back.fix_phrases, s.fix_phrases);
        assert!(active(&back, "再", "在"), "讀檔後重建生效的詞組");
        back.clear().unwrap();
        assert!(back.fix_phrases.is_empty() && back.habits().is_empty());
        assert_eq!(back.clears(), 1);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        // 舊版只記前後各一字的 fix_pairs 不要，其他紀錄照樣讀得到。
        let path = temp_path("fix-phrases-old");
        let entry = r#"{"prefix":"天氣很好","text":"出去玩","accepted":1,"typed":0,"rejected":0,"last_used":1800000000,"cloud_ok":true}"#;
        let pair = r#"{"from":"再","to":"在","accepted":5,"rejected":0,"last_used":1800000000,"contexts":[["天","家"]],"cloud_ok":true}"#;
        write_encrypted(
            &path,
            &format!(r#"{{"entries":[{entry}],"fix_pairs":[{pair}]}}"#),
        );
        let old = LearnStore::open_with_key(path.clone(), Some(KEY));
        assert_eq!(old.len(), 1);
        assert!(old.fix_phrases.is_empty() && old.habits().is_empty());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn fix_phrases_expire_with_retention() {
        let mut s = LearnStore::in_memory();
        learn(&mut s, "再家", "在家", 2);
        s.set_limits(100, 1, NOW + 2 * DAY_SECS);
        assert!(s.fix_phrases.is_empty() && s.habits().is_empty());
    }

    #[test]
    fn tail_and_clip_count_chars() {
        assert_eq!(tail("一二三", 2), "二三");
        assert_eq!(tail("一二", 5), "一二");
        assert_eq!(tail("", 5), "");
        assert_eq!(clip("短"), "短");
    }

    // ---- 自動選字 ----

    fn pick(key: &str, text: &str, default: &str, explicit: bool) -> Pick {
        Pick {
            key: key.into(),
            text: text.into(),
            default: default.into(),
            explicit,
        }
    }

    /// 碼 `x`（原預設「甲」）明確選 `text` 共 `n` 次。
    fn choose(s: &mut LearnStore, text: &str, n: usize) {
        for _ in 0..n {
            s.record_picks("cin:a", &[pick("x", text, "甲", true)], NOW);
        }
    }

    fn preferred(s: &LearnStore, ime: &str, key: &str) -> Option<String> {
        s.preferred(ime).get(key).cloned()
    }

    #[test]
    fn pick_needs_three_times_and_more_than_default() {
        let mut s = LearnStore::in_memory();
        choose(&mut s, "丙", 2);
        assert_eq!(preferred(&s, "cin:a", "x"), None);
        choose(&mut s, "丙", 1);
        assert_eq!(preferred(&s, "cin:a", "x").as_deref(), Some("丙"));
        assert_eq!(preferred(&s, "cin:b", "x"), None, "不同表分開記");
        // 接受原預設也計次；一樣多就換回來。
        for _ in 0..3 {
            s.record_picks("cin:a", &[pick("x", "甲", "甲", false)], NOW);
        }
        assert_eq!(preferred(&s, "cin:a", "x"), None);
        choose(&mut s, "丙", 1);
        assert_eq!(preferred(&s, "cin:a", "x").as_deref(), Some("丙"));
    }

    #[test]
    fn picks_start_only_with_an_explicit_other_choice() {
        let mut s = LearnStore::in_memory();
        s.record_picks("cin:a", &[pick("x", "甲", "甲", true)], NOW);
        s.record_picks("cin:a", &[pick("x", "丙", "甲", false)], NOW);
        assert!(s.picks.is_empty() && !s.dirty);
    }

    #[test]
    fn tied_picks_prefer_the_latest() {
        let mut s = LearnStore::in_memory();
        choose(&mut s, "乙", 3);
        choose(&mut s, "丙", 3);
        assert_eq!(preferred(&s, "cin:a", "x").as_deref(), Some("丙"));
        choose(&mut s, "丙", 1);
        choose(&mut s, "乙", 1);
        assert_eq!(preferred(&s, "cin:a", "x").as_deref(), Some("乙"));
    }

    #[test]
    fn halving_lets_the_default_come_back() {
        let mut s = LearnStore::in_memory();
        choose(&mut s, "乙", 1);
        choose(&mut s, "丙", 10);
        let counts = &s.picks["cin:a"]["x"].counts;
        assert_eq!(*counts, [("丙".to_string(), 5)], "減半後歸零的刪掉");
        choose(&mut s, "甲", 4);
        assert_eq!(preferred(&s, "cin:a", "x").as_deref(), Some("丙"));
        choose(&mut s, "甲", 1);
        assert_eq!(preferred(&s, "cin:a", "x"), None);
        // 一直用原預設：非預設字歸零後整組刪掉。
        choose(&mut s, "甲", 30);
        assert!(s.picks["cin:a"].is_empty());
    }

    /// 詞庫改了、原預設變成別的字：以現在的原預設為準，兩個方向都還換得過去。
    #[test]
    fn picks_follow_a_changed_default() {
        let mut s = LearnStore::in_memory();
        choose(&mut s, "丙", 4);
        for _ in 0..5 {
            s.record_picks("cin:a", &[pick("x", "甲", "丙", true)], NOW);
        }
        assert_eq!(preferred(&s, "cin:a", "x").as_deref(), Some("甲"));
    }

    #[test]
    fn picks_round_trip_clear_and_old_files() {
        let path = temp_path("picks");
        let mut s = LearnStore::open_with_key(path.clone(), Some(KEY));
        choose(&mut s, "丙", 3);
        s.save().unwrap();
        let mut back = LearnStore::open_with_key(path.clone(), Some(KEY));
        assert_eq!(back.picks, s.picks);
        assert_eq!(preferred(&back, "cin:a", "x").as_deref(), Some("丙"));
        back.clear().unwrap();
        assert!(back.picks.is_empty());
        assert_eq!(preferred(&back, "cin:a", "x"), None);
        // 沒有 picks 的舊檔照樣讀得到。
        let entry = r#"{"prefix":"天氣很好","text":"出去玩","accepted":1,"typed":0,"rejected":0,"last_used":1800000000}"#;
        write_encrypted(
            &path,
            &format!(r#"{{"entries":[{entry}],"fix_phrases":[]}}"#),
        );
        let old = LearnStore::open_with_key(path.clone(), Some(KEY));
        assert_eq!(old.len(), 1);
        assert!(old.picks.is_empty());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn picks_expire_and_are_capped() {
        let mut s = LearnStore::in_memory();
        choose(&mut s, "丙", 3);
        s.set_limits(100, 1, NOW + 2 * DAY_SECS);
        assert_eq!(preferred(&s, "cin:a", "x"), None);

        s.record_picks("cin:a", &[pick("old", "丙", "甲", true)], NOW - 1);
        let many: Vec<Pick> = (0..MAX_PICK_GROUPS)
            .map(|i| pick(&i.to_string(), "丙", "甲", true))
            .collect();
        s.record_picks("cin:b", &many, NOW);
        assert_eq!(s.picks["cin:b"].len(), MAX_PICK_GROUPS);
        assert!(s.picks["cin:a"].is_empty(), "丟最久沒用的");
    }
}
