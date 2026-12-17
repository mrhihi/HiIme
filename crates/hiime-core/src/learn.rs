//! 學習紀錄：記住使用者在什麼情境下接了什麼內容（選取的建議或自己打的），用來排序建議、
//! 放進 prompt 當範例，以及直接當本機候選。
//!
//! - 一筆紀錄是 `(prefix, text)`：`prefix` 是出建議時已輸入文字的結尾（最多 [`MAX_PREFIX_CHARS`] 字），
//!   `text` 是實際接下去的內容（[`MIN_TEXT_CHARS`]..=[`MAX_TEXT_CHARS`] 字），另記選取、自行輸入、
//!   略過的次數與最後使用時間。
//! - 查詢用 prefix 與目前已輸入結尾的最長共同後綴打分。
//! - 超過筆數上限或保留天數就淘汰。
//! - 另有統計（[`LearnStats`]），從上次清除起累計，和紀錄一起存檔。
//! - 存檔：設定檔旁的 `learning.bin`，內容是版本位元組 + 24 bytes nonce + XChaCha20-Poly1305
//!   加密的 JSON（`{entries, stats}`；舊版只有 entries 陣列，讀入時統計為 0）。金鑰 32 bytes 存在 macOS Keychain；非 macOS 或拿不到金鑰時只放記憶體。
//!
//! 時間由呼叫端傳入（unix 秒），方便測試。字數一律以字元（char）計。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;

pub const MAX_PREFIX_CHARS: usize = 12;
pub const MIN_TEXT_CHARS: usize = 2;
pub const MAX_TEXT_CHARS: usize = 30;
/// 查詢時 prefix 與已輸入結尾至少要有幾個字相同。
const MIN_COMMON_CHARS: usize = 2;
const FILE_VERSION: u8 = 1;
const NONCE_LEN: usize = 24;
/// 有異動後多久寫檔：存檔不走按鍵路徑，累積一段時間再寫。
const SAVE_DELAY: Duration = Duration::from_secs(30);
const DAY_SECS: u64 = 24 * 60 * 60;

/// 一次回合結束時寫入的訊號。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// 選取的建議（Tab 帶入或打字吻合）。
    Accepted,
    /// 沒選建議、自己打的內容。
    Typed,
    /// 顯示了但被略過的建議。
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    prefix: String,
    text: String,
    accepted: u32,
    typed: u32,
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
    /// 正向次數多於略過次數：可以當範例與加分。
    pub fn is_positive(&self) -> bool {
        self.accepted + self.typed > self.rejected
    }
}

/// 學習統計，從上次清除學習紀錄起累計。只在學習開啟、不是排除的 App／欄位時累計。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LearnStats {
    /// 寫入紀錄的選取、自行輸入、略過次數（累計數，紀錄淘汰後不會減少）。
    pub recorded_accepted: u64,
    pub recorded_typed: u64,
    pub recorded_rejected: u64,
    /// 顯示過本機候選的回合數，與其中最後採用本機候選的回合數。
    pub local_shown: u64,
    pub local_adopted: u64,
    /// 顯示過 AI 建議的回合數，與其中最後採用 AI 建議的回合數。
    pub ai_shown: u64,
    pub ai_adopted: u64,
}

/// `learning.bin` 解密後的內容（讀檔用）。
#[derive(Deserialize)]
struct FileData {
    entries: Vec<Entry>,
    #[serde(default)]
    stats: LearnStats,
}

/// 存檔用：借用 store 的內容序列化，不複製紀錄（格式同 [`FileData`]）。
#[derive(Serialize)]
struct FileDataRef<'a> {
    entries: &'a [Entry],
    stats: &'a LearnStats,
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
        }
        s.disk = Some((path, key));
        s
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

    /// 記一個建議回合的統計：回合中顯示過本機候選／AI 建議，以及最後採用的來源
    /// （`Some(true)` 本機候選、`Some(false)` AI 建議、`None` 沒有採用）。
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

    /// 記錄一筆訊號。`prefix` 取結尾 [`MAX_PREFIX_CHARS`] 字、`text` 取開頭 [`MAX_TEXT_CHARS`] 字；
    /// prefix 不足 [`MIN_COMMON_CHARS`] 字（查不到）或 text 不足 [`MIN_TEXT_CHARS`] 字時忽略。
    /// `cloud_ok` 為 `false`（在不可用雲端的 App 中記錄）時，這筆之後一直不能當雲端範例。
    pub fn record(&mut self, prefix: &str, text: &str, signal: Signal, cloud_ok: bool, now: u64) {
        let prefix = tail(prefix, MAX_PREFIX_CHARS);
        let text = clip(text);
        if prefix.chars().count() < MIN_COMMON_CHARS || text.chars().count() < MIN_TEXT_CHARS {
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
            Signal::Rejected => {
                e.rejected += 1;
                self.stats.recorded_rejected += 1;
            }
        }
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
        self.dirty = true;
        self.save()
    }

    /// 立即存檔（設定存檔、清除時用）；只放記憶體時什麼都不做。
    /// 先寫到暫存檔再改名，寫到一半中斷也不會留下壞檔。
    pub fn save(&mut self) -> Result<(), String> {
        let Some((path, key)) = &self.disk else {
            return Ok(());
        };
        let bytes = encrypt(&self.entries, &self.stats, key)?;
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
        if self.entries.len() != before {
            self.dirty = true;
        }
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

fn encrypt(entries: &[Entry], stats: &LearnStats, key: &[u8; 32]) -> Result<Vec<u8>, String> {
    let data = FileDataRef { entries, stats };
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
        s.record("丙丁", "略過的", Signal::Rejected, true, NOW + 1);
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
        s.record("今天天氣", "下雨", Signal::Rejected, true, NOW);
        // 太短而沒寫入的不算。
        s.record("今天天氣", "好", Signal::Typed, true, NOW);
        let st = s.stats();
        assert_eq!(
            (
                st.recorded_accepted,
                st.recorded_typed,
                st.recorded_rejected
            ),
            (2, 1, 1)
        );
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

    #[test]
    fn tail_and_clip_count_chars() {
        assert_eq!(tail("一二三", 2), "二三");
        assert_eq!(tail("一二", 5), "一二");
        assert_eq!(tail("", 5), "");
        assert_eq!(clip("短"), "短");
    }
}
