//! 上下文快取：記錄最近送出（commit）的文字，作為 AI 續寫的上下文。
//!
//! 每個 App 的紀錄分成段落：送出的文字接到最後一段，Enter、方向鍵等按鍵開始新的一段
//! （存成一筆 `"\n"` 紀錄，段落之間就以換行分隔）。交給 App 的 Backspace 從目前這段結尾刪一個字。
//! 每筆紀錄各自計算 TTL。
//!
//! 只放在記憶體，依 App 識別（bundle id 等）分桶。紀錄超過 TTL 就失效，每桶超過字元上限時
//! 丟掉最舊的紀錄。安全輸入（密碼欄位）與黑名單 App 一律不記錄。
//! 時間由呼叫端傳入（`now`），方便測試。

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::config::Privacy;

#[derive(Debug)]
pub struct ContextCache {
    ttl: Duration,
    max_chars: usize,
    blocklist: Vec<String>,
    buckets: HashMap<String, VecDeque<(Instant, String)>>,
}

impl ContextCache {
    pub fn new(ttl: Duration, max_chars: usize, blocklist: Vec<String>) -> Self {
        Self {
            ttl,
            max_chars,
            blocklist,
            buckets: HashMap::new(),
        }
    }

    pub fn from_privacy(p: &Privacy) -> Self {
        Self::new(
            Duration::from_secs(p.context_ttl_secs),
            p.context_max_chars,
            p.app_blocklist.clone(),
        )
    }

    /// 換成新的隱私設定：新黑名單內 App 的紀錄立即刪掉，其他紀錄依新的字元上限立即裁切；
    /// 新的 TTL 在下次讀寫時套用。
    pub fn set_privacy(&mut self, p: &Privacy) {
        self.ttl = Duration::from_secs(p.context_ttl_secs);
        self.max_chars = p.context_max_chars;
        self.blocklist = p.app_blocklist.clone();
        let (blocklist, max_chars) = (&self.blocklist, self.max_chars);
        self.buckets.retain(|app, bucket| {
            trim(bucket, max_chars);
            !blocklist.contains(app) && !bucket.is_empty()
        });
    }

    /// 這個 App／欄位是否不可記錄、不可觸發 AI。`secure` 是外殼回報的安全輸入或密碼欄位。
    pub fn is_excluded(&self, app: &str, secure: bool) -> bool {
        secure || self.blocklist.iter().any(|a| a == app)
    }

    /// 記錄一段送出的文字；排除的情況直接忽略。
    pub fn record(&mut self, app: &str, text: &str, secure: bool, now: Instant) {
        self.expire(now);
        if text.is_empty() || self.is_excluded(app, secure) {
            return;
        }
        let bucket = self.buckets.entry(app.to_string()).or_default();
        bucket.push_back((now, text.to_string()));
        trim(bucket, self.max_chars);
    }

    /// 開始新的一段（Enter、方向鍵等）。目前這段是空的時候不再分段。
    pub fn new_segment(&mut self, app: &str, secure: bool, now: Instant) {
        self.expire(now);
        let ended = self
            .buckets
            .get(app)
            .and_then(|b| b.back())
            .is_none_or(|(_, t)| t.ends_with('\n'));
        if !ended {
            self.record(app, "\n", secure, now);
        }
    }

    /// App 中刪了一個字（Backspace）：從目前這段結尾刪一個字；目前這段是空的就不動。
    pub fn backspace(&mut self, app: &str, now: Instant) {
        self.expire(now);
        let Some(bucket) = self.buckets.get_mut(app) else {
            return;
        };
        let Some((_, last)) = bucket.back_mut() else {
            return;
        };
        if last.ends_with('\n') {
            return;
        }
        last.pop();
        if last.is_empty() {
            bucket.pop_back();
        }
        if bucket.is_empty() {
            self.buckets.remove(app);
        }
    }

    /// 這個 App 仍在 TTL 內的文字，依時間順序串起來（段落之間是換行）。
    #[cfg(test)]
    pub fn recent(&mut self, app: &str, now: Instant) -> String {
        self.expire(now);
        self.buckets
            .get(app)
            .map(|b| b.iter().map(|(_, t)| t.as_str()).collect())
            .unwrap_or_default()
    }

    /// 這個 App 的（前文, 目前這段），見 [`split_context`]。
    pub fn recent_split(&mut self, app: &str, now: Instant, limit: usize) -> (String, String) {
        self.expire(now);
        let text: String = self
            .buckets
            .get(app)
            .map(|b| b.iter().map(|(_, t)| t.as_str()).collect())
            .unwrap_or_default();
        split_context(&text, limit)
    }

    /// 清掉所有 App 的過期紀錄，不只目前的 App：離開的 App 文字也不能留過 TTL。
    fn expire(&mut self, now: Instant) {
        let ttl = self.ttl;
        self.buckets.retain(|_, bucket| {
            while bucket
                .front()
                .is_some_and(|(t, _)| now.duration_since(*t) > ttl)
            {
                bucket.pop_front();
            }
            !bucket.is_empty()
        });
    }

    /// 清除所有 App 的快取。
    pub fn clear_all(&mut self) {
        self.buckets.clear();
    }
}

/// 以最後一個換行把文字切成（前文, 目前這段）。目前這段超過 `limit` 字時取結尾 `limit` 字；
/// 前文取結尾，補滿剩下的字數（開頭的換行去掉）。
pub fn split_context(text: &str, limit: usize) -> (String, String) {
    let (background, current) = match text.rfind('\n') {
        Some(i) => (&text[..i], &text[i + 1..]),
        None => ("", text),
    };
    let current = tail(current, limit);
    let rest = limit - current.chars().count();
    let background = tail(background, rest).trim_start_matches('\n');
    (background.to_string(), current.to_string())
}

/// 結尾 `n` 個字。
fn tail(s: &str, n: usize) -> &str {
    let count = s.chars().count();
    if count <= n {
        return s;
    }
    let skip = count - n;
    s.char_indices().nth(skip).map_or("", |(i, _)| &s[i..])
}

/// 超過字元上限時丟掉最舊的紀錄。
fn trim(bucket: &mut VecDeque<(Instant, String)>, max_chars: usize) {
    let mut total: usize = bucket.iter().map(|(_, t)| t.chars().count()).sum();
    while total > max_chars {
        let Some((_, old)) = bucket.pop_front() else {
            break;
        };
        total -= old.chars().count();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache() -> ContextCache {
        ContextCache::new(Duration::from_secs(60), 10, vec!["pw.manager".into()])
    }

    #[test]
    fn set_privacy_trims_and_drops_blocklisted() {
        let mut c = cache();
        let t = Instant::now();
        c.record("a", "一二三", false, t);
        c.record("a", "四五", false, t);
        c.record("b", "秘密", false, t);
        c.set_privacy(&Privacy {
            context_max_chars: 4,
            app_blocklist: vec!["b".into()],
            ..Privacy::default()
        });
        assert_eq!(c.recent("a", t), "四五");
        assert!(!c.buckets.contains_key("b"));
        assert!(c.is_excluded("b", false));
    }

    #[test]
    fn buckets_by_app() {
        let mut c = cache();
        let t = Instant::now();
        c.record("a", "你好", false, t);
        c.record("b", "世界", false, t);
        c.record("a", "嗎", false, t);
        assert_eq!(c.recent("a", t), "你好嗎");
        assert_eq!(c.recent("b", t), "世界");
        assert_eq!(c.recent("c", t), "");
    }

    #[test]
    fn expires_after_ttl() {
        let mut c = cache();
        let t = Instant::now();
        c.record("a", "舊", false, t);
        c.record("a", "新", false, t + Duration::from_secs(50));
        assert_eq!(c.recent("a", t + Duration::from_secs(60)), "舊新");
        assert_eq!(c.recent("a", t + Duration::from_secs(61)), "新");
        assert_eq!(c.recent("a", t + Duration::from_secs(200)), "");
    }

    #[test]
    fn expires_other_apps_too() {
        let mut c = cache();
        let t = Instant::now();
        c.record("a", "舊", false, t);
        c.record("b", "新", false, t + Duration::from_secs(61));
        assert!(!c.buckets.contains_key("a"));
    }

    #[test]
    fn drops_oldest_over_capacity() {
        let mut c = cache();
        let t = Instant::now();
        c.record("a", "一二三四五", false, t);
        c.record("a", "六七八九", false, t);
        assert_eq!(c.recent("a", t), "一二三四五六七八九");
        c.record("a", "十十", false, t);
        assert_eq!(c.recent("a", t), "六七八九十十");
        // 單筆就超過上限時整筆不保留。
        c.record("a", "超過十個字的一段很長的文字", false, t);
        assert_eq!(c.recent("a", t), "");
    }

    #[test]
    fn excludes_secure_and_blocklisted() {
        let mut c = cache();
        let t = Instant::now();
        c.record("a", "密碼", true, t);
        c.record("pw.manager", "秘密", false, t);
        assert_eq!(c.recent("a", t), "");
        assert_eq!(c.recent("pw.manager", t), "");
        assert!(c.is_excluded("a", true));
        assert!(c.is_excluded("pw.manager", false));
        assert!(!c.is_excluded("a", false));
    }

    #[test]
    fn enter_starts_new_segment_once() {
        let mut c = ContextCache::new(Duration::from_secs(60), 100, Vec::new());
        let t = Instant::now();
        c.new_segment("a", false, t);
        assert_eq!(c.recent("a", t), "");
        c.record("a", "你好", false, t);
        c.record("a", "嗎", false, t);
        c.new_segment("a", false, t);
        c.new_segment("a", false, t);
        c.record("a", "再見", false, t);
        assert_eq!(c.recent("a", t), "你好嗎\n再見");
        assert_eq!(
            c.recent_split("a", t, 100),
            ("你好嗎".to_string(), "再見".to_string())
        );
        // 安全輸入不記分段。
        c.new_segment("pw", true, t);
        assert_eq!(c.recent("pw", t), "");
    }

    #[test]
    fn backspace_deletes_from_current_segment_only() {
        let mut c = ContextCache::new(Duration::from_secs(60), 100, Vec::new());
        let t = Instant::now();
        c.record("a", "前文", false, t);
        c.new_segment("a", false, t);
        c.record("a", "一", false, t);
        c.record("a", "二三", false, t);
        c.backspace("a", t);
        assert_eq!(c.recent("a", t), "前文\n一二");
        c.backspace("a", t);
        c.backspace("a", t);
        assert_eq!(c.recent("a", t), "前文\n");
        // 目前這段已空：不刪到前一段。
        c.backspace("a", t);
        assert_eq!(c.recent("a", t), "前文\n");
        c.backspace("b", t);
        assert_eq!(c.recent("b", t), "");
    }

    #[test]
    fn backspace_removes_empty_bucket() {
        let mut c = cache();
        let t = Instant::now();
        c.record("a", "一", false, t);
        c.backspace("a", t);
        assert!(!c.buckets.contains_key("a"));
    }

    #[test]
    fn split_context_limits_total() {
        let s = split_context;
        assert_eq!(s("", 5), (String::new(), String::new()));
        assert_eq!(s("一二三", 5), (String::new(), "一二三".into()));
        assert_eq!(s("一二三四五六", 4), (String::new(), "三四五六".into()));
        // 前文取到 "\n丙丁"：開頭的換行去掉。
        assert_eq!(s("甲乙\n丙丁\n一二", 5), ("丙丁".into(), "一二".into()));
        assert_eq!(s("甲乙\n丙丁\n一二", 3), ("丁".into(), "一二".into()));
        assert_eq!(s("甲乙\n丙丁\n一二", 2), (String::new(), "一二".into()));
        assert_eq!(
            s("甲乙\n丙丁\n一二", 100),
            ("甲乙\n丙丁".into(), "一二".into())
        );
        assert_eq!(s("甲乙\n", 5), ("甲乙".into(), String::new()));
    }

    #[test]
    fn clear_all_removes_everything() {
        let mut c = cache();
        let t = Instant::now();
        c.record("a", "一", false, t);
        c.record("b", "二", false, t);
        c.clear_all();
        assert_eq!(c.recent("a", t), "");
        assert_eq!(c.recent("b", t), "");
    }
}
