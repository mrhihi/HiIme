//! 把續寫切成 chunk，讓 Tab 逐段帶入。
//!
//! 規則（沒有詞庫斷詞，用簡單規則）：
//! - 標點與空白接在前一段的結尾，之後開始新的一段。
//! - 漢字與非漢字（英數）交界處分段。
//! - 連續漢字每 4 個字切一段，避免一段太長。
//!
//! 所有分段依序接起來會等於原文。

const MAX_CJK_CHUNK: usize = 4;

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFF)
}

/// 標點、符號或空白：漢字與英數都算 alphanumeric，其他都視為分隔。
fn is_separator(c: char) -> bool {
    !c.is_alphanumeric()
}

pub fn segment(text: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut cur = String::new();
    let mut cjk_count = 0;
    for c in text.chars() {
        if !is_separator(c) {
            let flush = match cur.chars().last() {
                None => false,
                Some(last) if is_separator(last) => true,
                Some(last) => {
                    is_cjk(last) != is_cjk(c) || (is_cjk(c) && cjk_count == MAX_CJK_CHUNK)
                }
            };
            if flush {
                chunks.push(std::mem::take(&mut cur));
                cjk_count = 0;
            }
            if is_cjk(c) {
                cjk_count += 1;
            }
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_punctuation_and_space() {
        assert_eq!(
            segment("去公園，然後吃飯。好 ok"),
            ["去公園，", "然後吃飯。", "好 ", "ok"]
        );
    }

    #[test]
    fn splits_long_cjk_runs_by_four() {
        assert_eq!(
            segment("我們一起去公園散步吧"),
            ["我們一起", "去公園散", "步吧"]
        );
    }

    #[test]
    fn splits_between_scripts() {
        assert_eq!(segment("用iPhone 15拍照"), ["用", "iPhone ", "15", "拍照"]);
    }

    #[test]
    fn keeps_consecutive_punctuation_together() {
        assert_eq!(segment("「好啊。」他說"), ["「", "好啊。」", "他說"]);
    }

    #[test]
    fn concatenation_equals_input() {
        for s in ["", "，", "abc def", "今天天氣很好，我們去公園散步吧！"] {
            assert_eq!(segment(s).concat(), s);
        }
    }
}
