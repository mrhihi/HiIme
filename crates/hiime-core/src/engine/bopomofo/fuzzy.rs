//! 近音：錯字修正用的讀音變化與單字同音索引。
//!
//! 一個音節的近音讀音是：
//! - 聲調不同（一聲沒有符號，其他是 ˊ ˇ ˋ ˙，寫在音節最後）；
//! - 捲舌音互換：聲母 ㄓ↔ㄗ、ㄔ↔ㄘ、ㄕ↔ㄙ（任何聲調）；
//! - ㄣ／ㄥ 不分：韻母 ㄣ↔ㄥ、ㄧㄣ↔ㄧㄥ，聲調相同（「因該」要「應該」）。ㄨㄣ／ㄨㄥ、ㄩㄣ／ㄩㄥ 發音差很多
//!   （「准」和「種」、「運」和「用」），不算。這種候選另有上限（[`MAX_NASAL`]），排在其他近音之後，
//!   不會擠掉它們。
//!
//! [`Homophones`] 給字根表用：由注音詞庫的單字建立「字 → 讀音」與「讀音 → 字」，
//! 查一個字的同音字（同讀音，含聲調）與近音字。

use std::collections::HashMap;

use super::Dictionary;
use crate::engine::{Alt, AltKind};

const TONES: [&str; 5] = ["", "ˊ", "ˇ", "ˋ", "˙"];
const RETROFLEX: [(char, char); 3] = [('ㄓ', 'ㄗ'), ('ㄔ', 'ㄘ'), ('ㄕ', 'ㄙ')];

/// 每個字最多幾個完全同音的候選。
pub const MAX_SAME_SOUND: usize = 8;
/// 每個字（詞）最多幾個近音的候選。
pub const MAX_NEAR_SOUND: usize = 8;
/// 每個字（詞）最多幾個 ㄣ／ㄥ 不分的近音候選，和 [`MAX_NEAR_SOUND`] 分開算。
pub const MAX_NASAL: usize = 8;

/// 把音節拆成（不含聲調的部分, 聲調符號）。
fn split_tone(syllable: &str) -> (&str, &str) {
    match syllable.char_indices().last() {
        Some((i, 'ˊ' | 'ˇ' | 'ˋ' | '˙')) => (&syllable[..i], &syllable[i..]),
        _ => (syllable, ""),
    }
}

/// 捲舌音互換後的音節主體；聲母不是 ㄓㄔㄕㄗㄘㄙ 時回傳 `None`。
fn swap_retroflex(base: &str) -> Option<String> {
    let mut chars = base.chars();
    let first = chars.next()?;
    let swapped = RETROFLEX.iter().find_map(|&(a, b)| {
        if first == a {
            Some(b)
        } else if first == b {
            Some(a)
        } else {
            None
        }
    })?;
    Some(std::iter::once(swapped).chain(chars).collect())
}

/// `syllable` 的韻母 ㄣ、ㄥ 互換後的讀音（聲調不變）；不是這種韻母，或前面有 ㄨ、ㄩ 時回傳 `None`。
pub fn swap_nasal(syllable: &str) -> Option<String> {
    let (base, tone) = split_tone(syllable);
    let (rest, swapped) = if let Some(rest) = base.strip_suffix('ㄣ') {
        (rest, 'ㄥ')
    } else {
        (base.strip_suffix('ㄥ')?, 'ㄣ')
    };
    (!rest.ends_with(['ㄨ', 'ㄩ'])).then(|| format!("{rest}{swapped}{tone}"))
}

/// `syllable` 的聲調與捲舌音近音讀音（不含它自己；ㄣ／ㄥ 見 [`swap_nasal`]）：先是同主體的其他聲調，
/// 再來是捲舌音互換後的各聲調。
pub fn near_syllables(syllable: &str) -> Vec<String> {
    let (base, tone) = split_tone(syllable);
    let mut out: Vec<String> = TONES
        .iter()
        .filter(|t| **t != tone)
        .map(|t| format!("{base}{t}"))
        .collect();
    if let Some(swapped) = swap_retroflex(base) {
        out.extend(TONES.iter().map(|t| format!("{swapped}{t}")));
    }
    out
}

/// 單字的同音與近音索引。
#[derive(Debug, Default)]
pub struct Homophones {
    /// 字 → 讀音（破音字有多個）。
    readings: HashMap<String, Vec<String>>,
    /// 讀音 → 單字與分數，分數高的在前。
    chars: HashMap<String, Vec<(String, f64)>>,
}

impl Homophones {
    /// 由詞庫中單音節、單字的條目建立。
    pub fn from_dictionary(dict: &Dictionary) -> Self {
        let mut out = Self::default();
        for (reading, list) in dict.single_syllables() {
            for (text, score) in list.iter().filter(|(t, _)| t.chars().count() == 1) {
                out.readings
                    .entry(text.clone())
                    .or_default()
                    .push(reading.to_string());
                out.chars
                    .entry(reading.to_string())
                    .or_default()
                    .push((text.clone(), *score));
            }
        }
        out
    }

    /// 詞庫中有沒有這個單字的讀音。
    pub fn contains(&self, ch: &str) -> bool {
        self.readings.contains_key(ch)
    }

    /// 單字的分數；破音字取所有讀音中最高的。詞庫沒有時回傳 `None`。
    pub fn score(&self, ch: &str) -> Option<f64> {
        self.readings
            .get(ch)?
            .iter()
            .flat_map(|r| &self.chars[r])
            .filter(|(text, _)| text == ch)
            .map(|(_, score)| *score)
            .max_by(f64::total_cmp)
    }

    /// `ch` 的同音字（任一讀音完全相同，最多 [`MAX_SAME_SOUND`] 個）、近音字（最多
    /// [`MAX_NEAR_SOUND`] 個）與 ㄣ／ㄥ 不分的近音字（最多 [`MAX_NASAL`] 個），依這個順序、各自依分數
    /// 排序；不含 `ch` 自己，不重複。
    pub fn alts(&self, ch: &str) -> Vec<Alt> {
        let Some(readings) = self.readings.get(ch) else {
            return Vec::new();
        };
        let same = readings.iter().map(String::as_str);
        let near: Vec<String> = readings.iter().flat_map(|r| near_syllables(r)).collect();
        let nasal: Vec<String> = readings.iter().filter_map(|r| swap_nasal(r)).collect();
        let mut out: Vec<Alt> = Vec::new();
        self.collect(ch, same, MAX_SAME_SOUND, AltKind::Homophone, &mut out);
        for (near, max) in [(near, MAX_NEAR_SOUND), (nasal, MAX_NASAL)] {
            let near = near.iter().map(String::as_str);
            self.collect(ch, near, max, AltKind::NearHomophone, &mut out);
        }
        out
    }

    fn collect<'a>(
        &self,
        ch: &str,
        readings: impl Iterator<Item = &'a str>,
        max: usize,
        kind: AltKind,
        out: &mut Vec<Alt>,
    ) {
        let mut found: Vec<&(String, f64)> = readings
            .filter_map(|r| self.chars.get(r))
            .flatten()
            .collect();
        found.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut added = 0;
        for (text, _) in found {
            if added == max {
                break;
            }
            if text == ch || out.iter().any(|a| a.text == *text) {
                continue;
            }
            out.push(Alt {
                text: text.clone(),
                kind,
            });
            added += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_syllables_cover_tones_and_retroflex() {
        assert_eq!(
            near_syllables("ㄒㄧㄤˇ"),
            ["ㄒㄧㄤ", "ㄒㄧㄤˊ", "ㄒㄧㄤˋ", "ㄒㄧㄤ˙"]
        );
        let near = near_syllables("ㄓˋ");
        assert!(near.contains(&"ㄓ".to_string()));
        assert!(near.contains(&"ㄗˋ".to_string()));
        assert!(near.contains(&"ㄗ".to_string()));
        assert!(!near.contains(&"ㄓˋ".to_string()));
        assert!(near_syllables("ㄙㄨ").contains(&"ㄕㄨˇ".to_string()));
    }

    #[test]
    fn swap_nasal_keeps_tone_and_skips_rounded_medials() {
        assert_eq!(swap_nasal("ㄧㄣ").as_deref(), Some("ㄧㄥ"));
        assert_eq!(swap_nasal("ㄒㄧㄥˋ").as_deref(), Some("ㄒㄧㄣˋ"));
        assert_eq!(swap_nasal("ㄕㄣˊ").as_deref(), Some("ㄕㄥˊ"));
        for s in ["ㄓㄨㄣˇ", "ㄓㄨㄥˇ", "ㄩㄣˋ", "ㄩㄥˋ", "ㄕㄢ", "ㄤˊ", "ㄧ"] {
            assert_eq!(swap_nasal(s), None, "{s}");
        }
    }

    #[test]
    fn nasal_alts_come_last_with_their_own_limit() {
        // ㄧㄣ 的近音（其他聲調）有 10 個字、ㄧㄥ 有 10 個字，兩種各取 8 個，互不影響。
        let mut near = String::from("ㄧㄣ 因 -3.0\n");
        for (i, c) in "一二三四五六七八九十".chars().enumerate() {
            near.push_str(&format!("ㄧㄣˊ {c} -4.{i}\n"));
        }
        let mut both = near.clone();
        for (i, c) in "甲乙丙丁戊己庚辛壬癸".chars().enumerate() {
            both.push_str(&format!("ㄧㄥ {c} -2.{i}\n"));
        }
        // 聲調不同又 ㄣ／ㄥ 不分的不算。
        both.push_str("ㄧㄥˋ 硬 -1.0\n");
        let alts = |dict: &str| Homophones::from_dictionary(&Dictionary::parse(dict)).alts("因");
        let (before, after) = (alts(&near), alts(&both));
        assert_eq!(before.len(), MAX_NEAR_SOUND);
        assert_eq!(after[..before.len()], before, "原本的候選與順序不變");
        let nasal: String = after[before.len()..].iter().map(|a| &*a.text).collect();
        assert_eq!(nasal, "甲乙丙丁戊己庚辛");
        assert!(after.iter().all(|a| a.kind == AltKind::NearHomophone));
    }

    const DICT: &str = "\
ㄒㄧㄤˇ 想 -3.0
ㄒㄧㄤˇ 享 -3.5
ㄒㄧㄤ 相 -3.2
ㄒㄧㄤˋ 相 -3.1
ㄒㄧㄤˋ 向 -3.3
ㄒㄧㄤ-ㄒㄧㄣˋ 相信 -4.0
ㄗˋ 自 -3.0
ㄓˋ 至 -3.4
";

    #[test]
    fn alts_list_same_sound_then_near_sound() {
        let h = Homophones::from_dictionary(&Dictionary::parse(DICT));
        let alts = h.alts("想");
        let alts: Vec<(&str, AltKind)> = alts.iter().map(|a| (a.text.as_str(), a.kind)).collect();
        assert_eq!(
            alts,
            [
                ("享", AltKind::Homophone),
                ("相", AltKind::NearHomophone),
                ("向", AltKind::NearHomophone),
            ]
        );
        let alts: Vec<String> = h.alts("自").into_iter().map(|a| a.text).collect();
        assert_eq!(alts, ["至"], "捲舌音互換");
        assert!(h.alts("不在詞庫").is_empty());
        assert!(h.contains("想"));
        assert!(!h.contains("相信") && !h.contains("無"), "只看單字");
    }

    #[test]
    fn score_takes_the_best_reading() {
        // 「相」最高分的讀音在後，「行」在前。
        let dict = format!("{DICT}ㄒㄧㄥˊ 行 -3.0\nㄏㄤˊ 行 -3.6\n");
        let h = Homophones::from_dictionary(&Dictionary::parse(&dict));
        assert_eq!(h.score("相"), Some(-3.1));
        assert_eq!(h.score("行"), Some(-3.0));
        assert_eq!(h.score("向"), Some(-3.3), "不是同音的「相」的分數");
        assert_eq!(h.score("相信"), None, "只看單字");
    }
}
