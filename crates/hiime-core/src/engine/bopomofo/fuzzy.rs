//! 近音：錯字修正用的讀音變化與單字同音索引。
//!
//! 一個音節的近音讀音是：
//! - 聲調不同（一聲沒有符號，其他是 ˊ ˇ ˋ ˙，寫在音節最後）；
//! - 捲舌音互換：聲母 ㄓ↔ㄗ、ㄔ↔ㄘ、ㄕ↔ㄙ（任何聲調）。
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

/// `syllable` 的近音讀音（不含它自己）：先是同主體的其他聲調，再來是捲舌音互換後的各聲調。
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

    /// `ch` 的同音字（任一讀音完全相同，最多 [`MAX_SAME_SOUND`] 個）與近音字（最多
    /// [`MAX_NEAR_SOUND`] 個），各自依分數排序，同音的在前；不含 `ch` 自己，不重複。
    pub fn alts(&self, ch: &str) -> Vec<Alt> {
        let Some(readings) = self.readings.get(ch) else {
            return Vec::new();
        };
        let same = readings.iter().map(String::as_str);
        let near: Vec<String> = readings.iter().flat_map(|r| near_syllables(r)).collect();
        let mut out: Vec<Alt> = Vec::new();
        self.collect(ch, same, MAX_SAME_SOUND, AltKind::Homophone, &mut out);
        self.collect(
            ch,
            near.iter().map(String::as_str),
            MAX_NEAR_SOUND,
            AltKind::NearHomophone,
            &mut out,
        );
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
    }
}
