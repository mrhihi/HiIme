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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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

    /// 糾正不合法的拼寫：改一處或兩處後 `valid`（詞庫有這個拼寫，不看聲調）的剛好只有一種時回傳它；
    /// 沒有或有歧義時回傳 `None`。只改其中一處就合法的，不算改兩處的結果。
    pub fn correct(&self, valid: impl Fn(&Composer) -> bool) -> Option<Composer> {
        let found: Vec<Composer> = self.variants().into_iter().filter(valid).collect();
        let mut minimal = found
            .iter()
            .filter(|c| !found.iter().any(|v| v != *c && self.is_between(v, c)));
        let first = minimal.next()?;
        minimal.next().is_none().then_some(*first)
    }

    /// `v` 改的每一處，`c` 都同樣改了。
    fn is_between(&self, v: &Composer, c: &Composer) -> bool {
        (v.initial == self.initial || v.initial == c.initial)
            && (v.medial == self.medial || v.medial == c.medial)
            && (v.final_ == self.final_ || v.final_ == c.final_)
    }

    /// 常見拼寫錯誤改一處或兩處後的拼寫（不一定合法）：
    /// - 介音：有聲母和介音時，換掉或拿掉介音；ㄐㄑㄒ 後面沒有介音時補 ㄧ、ㄩ；
    /// - 聲母：ㄓㄔㄕ、ㄗㄘㄙ 後面是 ㄧ、ㄩ 時換成 ㄐㄑㄒ；
    /// - 韻母：原本有介音、改完的介音是 ㄧ、ㄩ 時，ㄜ 換成 ㄝ。
    fn variants(&self) -> Vec<Composer> {
        const NARROW: [Option<char>; 2] = [Some('ㄧ'), Some('ㄩ')];

        let mut initials = vec![self.initial];
        if NARROW.contains(&self.medial) {
            match self.initial {
                Some('ㄓ' | 'ㄗ') => initials.push(Some('ㄐ')),
                Some('ㄔ' | 'ㄘ') => initials.push(Some('ㄑ')),
                Some('ㄕ' | 'ㄙ') => initials.push(Some('ㄒ')),
                _ => {}
            }
        }
        let mut medials = vec![self.medial];
        if self.initial.is_some() && self.medial.is_some() {
            let all = [None, Some('ㄧ'), Some('ㄨ'), Some('ㄩ')];
            medials.extend(all.into_iter().filter(|m| *m != self.medial));
        } else if matches!(self.initial, Some('ㄐ' | 'ㄑ' | 'ㄒ')) {
            medials.extend(NARROW);
        }

        let mut out = Vec::new();
        for &initial in &initials {
            for &medial in &medials {
                let mut finals = vec![self.final_];
                if self.final_ == Some('ㄜ') && self.medial.is_some() && NARROW.contains(&medial) {
                    finals.push(Some('ㄝ'));
                }
                for final_ in finals {
                    let changes = [
                        initial != self.initial,
                        medial != self.medial,
                        final_ != self.final_,
                    ];
                    if (1..=2).contains(&changes.iter().filter(|c| **c).count()) {
                        out.push(Composer {
                            initial,
                            medial,
                            final_,
                        });
                    }
                }
            }
        }
        out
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

    fn composer(spelling: &str) -> Composer {
        let mut c = Composer::default();
        spelling.chars().for_each(|p| c.push(p));
        c
    }

    #[test]
    fn variants_list_every_allowed_change() {
        let cases: [(&str, &[&str]); 15] = [
            // 韻母，以及介音＋韻母。
            ("ㄐㄩㄜ", &["ㄐㄩㄝ", "ㄐㄜ", "ㄐㄧㄜ", "ㄐㄧㄝ", "ㄐㄨㄜ"]),
            ("ㄐㄨㄜ", &["ㄐㄜ", "ㄐㄧㄜ", "ㄐㄧㄝ", "ㄐㄩㄜ", "ㄐㄩㄝ"]),
            ("ㄌㄨㄜ", &["ㄌㄜ", "ㄌㄧㄜ", "ㄌㄧㄝ", "ㄌㄩㄜ", "ㄌㄩㄝ"]),
            // 沒有聲母時介音不動。
            ("ㄩㄜ", &["ㄩㄝ"]),
            ("ㄨㄜ", &[]),
            // 只有介音。
            ("ㄅㄨㄥ", &["ㄅㄥ", "ㄅㄧㄥ", "ㄅㄩㄥ"]),
            ("ㄐㄨ", &["ㄐ", "ㄐㄧ", "ㄐㄩ"]),
            ("ㄐㄨㄢ", &["ㄐㄢ", "ㄐㄧㄢ", "ㄐㄩㄢ"]),
            // 補介音；原本沒有介音時不改韻母，其他聲母不補。
            ("ㄐㄠ", &["ㄐㄧㄠ", "ㄐㄩㄠ"]),
            ("ㄐㄜ", &["ㄐㄧㄜ", "ㄐㄩㄜ"]),
            ("ㄅㄜ", &[]),
            // 聲母，以及聲母＋介音。
            (
                "ㄕㄩ",
                &["ㄕ", "ㄕㄧ", "ㄕㄨ", "ㄒㄩ", "ㄒ", "ㄒㄧ", "ㄒㄨ"],
            ),
            (
                "ㄘㄧ",
                &["ㄘ", "ㄘㄨ", "ㄘㄩ", "ㄑㄧ", "ㄑ", "ㄑㄨ", "ㄑㄩ"],
            ),
            ("ㄓㄨㄤ", &["ㄓㄤ", "ㄓㄧㄤ", "ㄓㄩㄤ"]),
            // 三處都改的（ㄒㄧㄝ）不列。
            (
                "ㄕㄩㄜ",
                &[
                    "ㄕㄜ",
                    "ㄕㄧㄜ",
                    "ㄕㄨㄜ",
                    "ㄕㄩㄝ",
                    "ㄕㄧㄝ",
                    "ㄒㄩㄜ",
                    "ㄒㄜ",
                    "ㄒㄧㄜ",
                    "ㄒㄨㄜ",
                    "ㄒㄩㄝ",
                ],
            ),
        ];
        for (typed, expected) in cases {
            let mut got: Vec<String> = composer(typed)
                .variants()
                .iter()
                .map(Composer::display)
                .collect();
            let mut expected = expected.to_vec();
            got.sort();
            expected.sort();
            assert_eq!(got, expected, "{typed}");
        }
    }

    #[test]
    fn correct_needs_a_single_minimal_change() {
        let correct = |typed: &str, valid: &[&str]| {
            composer(typed)
                .correct(|c| valid.contains(&c.display().as_str()))
                .map(|c| c.display())
        };
        // 改一處就合法，不考慮多改介音的 ㄐㄧㄝ。
        let both = ["ㄐㄩㄝ", "ㄐㄧㄝ"];
        assert_eq!(correct("ㄐㄩㄜ", &both).as_deref(), Some("ㄐㄩㄝ"));
        // 改一處不合法時，改兩處的才算。
        assert_eq!(correct("ㄐㄩㄜ", &["ㄐㄧㄝ"]).as_deref(), Some("ㄐㄧㄝ"));
        assert_eq!(correct("ㄐㄨㄜ", &both), None, "兩種都要改兩處");
        assert_eq!(
            correct("ㄌㄨㄜ", &["ㄌㄜ", "ㄌㄩㄝ"]),
            None,
            "改的地方不同，不能排除"
        );
        assert_eq!(correct("ㄅㄨㄥ", &["ㄅㄥ", "ㄅㄧㄥ"]), None);
        assert_eq!(correct("ㄅㄨㄥ", &[]), None);
    }
}
