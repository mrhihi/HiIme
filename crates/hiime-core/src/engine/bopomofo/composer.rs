//! 標準大千鍵盤配置與注音組合器（單一音節）。

/// 大千配置下一個按鍵代表的符號。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Symbol {
    /// 聲母、介音、韻母。
    Phone(char),
    /// 聲調：ˊ ˇ ˋ ˙（一聲由 Space 表示）。
    Tone(char),
}

/// 標準大千配置：鍵盤字元 → 注音符號。不在表內的字元回傳 `None`。
#[rustfmt::skip]
pub fn daqian(key: char) -> Option<Symbol> {
    let phone = match key {
        '1' => 'ㄅ', 'q' => 'ㄆ', 'a' => 'ㄇ', 'z' => 'ㄈ',
        '2' => 'ㄉ', 'w' => 'ㄊ', 's' => 'ㄋ', 'x' => 'ㄌ',
        'e' => 'ㄍ', 'd' => 'ㄎ', 'c' => 'ㄏ',
        'r' => 'ㄐ', 'f' => 'ㄑ', 'v' => 'ㄒ',
        '5' => 'ㄓ', 't' => 'ㄔ', 'g' => 'ㄕ', 'b' => 'ㄖ',
        'y' => 'ㄗ', 'h' => 'ㄘ', 'n' => 'ㄙ',
        'u' => 'ㄧ', 'j' => 'ㄨ', 'm' => 'ㄩ',
        '8' => 'ㄚ', 'i' => 'ㄛ', 'k' => 'ㄜ', ',' => 'ㄝ',
        '9' => 'ㄞ', 'o' => 'ㄟ', 'l' => 'ㄠ', '.' => 'ㄡ',
        '0' => 'ㄢ', 'p' => 'ㄣ', ';' => 'ㄤ', '/' => 'ㄥ', '-' => 'ㄦ',
        '6' => return Some(Symbol::Tone('ˊ')),
        '3' => return Some(Symbol::Tone('ˇ')),
        '4' => return Some(Symbol::Tone('ˋ')),
        '7' => return Some(Symbol::Tone('˙')),
        _ => return None,
    };
    Some(Symbol::Phone(phone))
}

/// 組合中的一個音節。聲母、介音、韻母各一格，同類符號後打的覆蓋先打的。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composer {
    initial: Option<char>,
    medial: Option<char>,
    final_: Option<char>,
}

impl Composer {
    pub fn is_empty(&self) -> bool {
        self.initial.is_none() && self.medial.is_none() && self.final_.is_none()
    }

    /// 放入聲母／介音／韻母。
    pub fn push(&mut self, phone: char) {
        match phone {
            'ㄅ'..='ㄙ' => self.initial = Some(phone),
            'ㄧ'..='ㄩ' => self.medial = Some(phone),
            _ => self.final_ = Some(phone),
        }
    }

    /// 刪掉最後一個符號（依韻母、介音、聲母的順序）。
    pub fn pop(&mut self) {
        if self.final_.take().is_none() && self.medial.take().is_none() {
            self.initial = None;
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// 目前已打的符號（不含聲調），用於 preedit 顯示。
    pub fn display(&self) -> String {
        [self.initial, self.medial, self.final_]
            .iter()
            .flatten()
            .collect()
    }

    /// 加上聲調組成讀音字串，格式同詞庫（一聲不加符號，例：`ㄋㄧˇ`、`ㄏㄠ`、`ㄉㄜ˙`）。
    pub fn reading(&self, tone: Option<char>) -> String {
        let mut s = self.display();
        s.extend(tone);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compose(keys: &str) -> String {
        let mut c = Composer::default();
        let mut tone = None;
        for k in keys.chars() {
            match daqian(k).unwrap() {
                Symbol::Phone(p) => c.push(p),
                Symbol::Tone(t) => tone = Some(t),
            }
        }
        c.reading(tone)
    }

    #[test]
    fn daqian_keys_compose_syllables() {
        assert_eq!(compose("su3"), "ㄋㄧˇ");
        assert_eq!(compose("cl3"), "ㄏㄠˇ");
        assert_eq!(compose("2k7"), "ㄉㄜ˙");
        assert_eq!(compose("5j/"), "ㄓㄨㄥ");
        assert_eq!(compose("vm,6"), "ㄒㄩㄝˊ");
    }

    #[test]
    fn same_class_overrides_and_order_is_normalized() {
        // 先打韻母再打聲母，讀音仍是聲母在前；同類後打覆蓋先打。
        assert_eq!(compose("lc3"), "ㄏㄠˇ");
        assert_eq!(compose("scl3"), "ㄏㄠˇ");
    }

    #[test]
    fn pop_removes_last_slot() {
        let mut c = Composer::default();
        for p in ['ㄋ', 'ㄧ', 'ㄠ'] {
            c.push(p);
        }
        c.pop();
        assert_eq!(c.display(), "ㄋㄧ");
        c.pop();
        c.pop();
        assert!(c.is_empty());
    }
}
