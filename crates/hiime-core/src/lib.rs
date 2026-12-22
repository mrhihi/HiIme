//! HiIme 共用核心：輸入法引擎、上下文快取、關聯字詞、錯字修正、詞語檔與設定。

pub mod ai;
pub mod assoc;
pub mod config;
pub mod context;
pub mod correct;
pub mod engine;
pub mod learn;
pub mod session;
pub mod words;

/// 核心版本，取自 Cargo 套件版本。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    #[test]
    fn version_is_set() {
        assert!(!super::VERSION.is_empty());
    }
}
