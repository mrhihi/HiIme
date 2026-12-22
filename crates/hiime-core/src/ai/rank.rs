//! 多個續寫的取捨：信心截斷、排序、去重。

use super::Suggestion;
use super::segment::segment;
use crate::config::LengthPref;
use crate::learn::{Hit, clip};

/// 歷史相似度只看 `history` 的最後這麼多字：較早的內容和目前要接的句子關係較遠。
const HISTORY_TAIL_CHARS: usize = 100;
/// 常見虛字：兩個字都在這裡的字對（例如「我們」「是一」）幾乎出現在任何歷史中，不計入歷史相似度。
const COMMON_CHARS: &str = "的了是我你他她們在有就也和不這那一個";
/// 候選含詞語檔的詞時的加分；小於一個順位（0.3），不蓋過模型順序。
const KNOWN_WORD_BONUS: f32 = 0.2;

/// 回傳排序後、已分段的候選（每個候選是一串 chunk）。
///
/// 1. 分段；有分段信心時，從第一個低於 `min_confidence` 的段落起截斷。
/// 2. 排序分數 = 長度分數（在 [`LengthPref::range`] 區間內 1，超出依距離扣分，見 `length_score`）
///    + 0.3 × (與 `history` 最後 100 字（`HISTORY_TAIL_CHARS`）的相似度 − 順位)，相似度略過兩字都是常見虛字的字對
///    + 平均信心（有才算）
///    + 0.8 × 與學習紀錄（`hits` 中正向的）的最大相似度；和略過次數多於正向次數的紀錄相同時 − 0.5
///    + 0.2（`known(候選)` 為真：候選含詞語檔的詞，或和已輸入結尾接成詞語檔的詞；判斷由呼叫端給）。
/// 3. 去掉重複的候選，以及是更高排名候選前綴的候選。
///
/// 順位：`suggestions` 的前 `model_start` 個是本機候選，之後是模型輸出，兩組各自從 0 起算，
/// 模型首選不因前面有本機候選而被扣分。
///
/// 順位權重和歷史權重相同，所以單靠歷史相似度不會讓候選超過排在它前一位的候選（同分時保留模型順序）；
/// 詞語加分 0.2 也小於一個順位的 0.3，同樣單靠它不會超過前一位，和其他項目加起來才可能。
pub fn rank(
    suggestions: Vec<Suggestion>,
    history: &str,
    pref: LengthPref,
    min_confidence: f32,
    hits: &[Hit],
    model_start: usize,
    known: &dyn Fn(&str) -> bool,
) -> Vec<Vec<String>> {
    let history = history
        .char_indices()
        .rev()
        .nth(HISTORY_TAIL_CHARS - 1)
        .map_or(history, |(i, _)| &history[i..]);
    let mut scored: Vec<(f32, Vec<String>)> = suggestions
        .into_iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let mut chunks = segment(s.text.trim());
            let mut conf_mean = 0.0;
            if let Some(conf) = &s.confidence {
                let keep = conf
                    .iter()
                    .position(|&c| c < min_confidence)
                    .unwrap_or(conf.len());
                chunks.truncate(keep);
                if keep > 0 {
                    conf_mean = conf[..keep].iter().sum::<f32>() / keep as f32;
                }
            }
            if chunks.is_empty() {
                return None;
            }
            let text = chunks.concat();
            let order = if i < model_start { i } else { i - model_start };
            // 歷史相似度和順位合成一項：相似度為 1 時在整數間相減，結果精確，不會因捨入超過前一位。
            let score = length_score(&text, pref)
                + 0.3 * (similarity(&text, history, true) - order as f32)
                + conf_mean
                + learned_score(&text, hits)
                + if known(&text) { KNOWN_WORD_BONUS } else { 0.0 };
            Some((score, chunks))
        })
        .collect();
    // 穩定排序：同分時保留模型給的順序。
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut kept: Vec<Vec<String>> = Vec::new();
    for (_, chunks) in scored {
        let text = chunks.concat();
        if !kept.iter().any(|k| k.concat().starts_with(&text)) {
            kept.push(chunks);
        }
    }
    kept
}

/// 學習紀錄的加減分：0.8 × 與正向紀錄的最大相似度；和略過次數多於正向次數的紀錄相同（紀錄只存開頭
/// [`crate::learn::MAX_TEXT_CHARS`] 字，所以比對截斷後的文字）時 − 0.5。
fn learned_score(text: &str, hits: &[Hit]) -> f32 {
    let best = hits
        .iter()
        .filter(|h| h.is_positive())
        .map(|h| similarity(text, &h.text, false))
        .fold(0.0, f32::max);
    let rejected = hits
        .iter()
        .any(|h| h.rejected > h.accepted + h.typed && h.text == clip(text));
    0.8 * best - if rejected { 0.5 } else { 0.0 }
}

/// 長度在偏好的區間（[`LengthPref::range`]，和 prompt 要求的字數相同）內得 1；超出時依離最近邊界的
/// 距離相對於該邊界的比例扣分，0..=1。短於下界時是 `字數 / 下界`，長於上界時超出上界一倍就是 0。
/// 兩側各用自己的邊界當比例尺，Long 偏好下 2 個字的候選才不會因上界 40 很大而幾乎不扣分。
fn length_score(text: &str, pref: LengthPref) -> f32 {
    let (lo, hi) = pref.range();
    let len = text.chars().count();
    let (dist, bound) = if len < lo {
        (lo - len, lo)
    } else if len > hi {
        (len - hi, hi)
    } else {
        return 1.0;
    };
    1.0 - (dist as f32 / bound as f32).min(1.0)
}

/// 候選的相鄰字對（bigram）有多少比例出現在 `other` 中，0..=1。`skip_common` 時兩字都是
/// [`COMMON_CHARS`] 的字對不算（分子分母都不算）；沒有可算的字對時是 0。
fn similarity(text: &str, other: &str, skip_common: bool) -> f32 {
    let chars: Vec<char> = text.chars().collect();
    let pairs: Vec<&[char]> = chars
        .windows(2)
        .filter(|w| !(skip_common && w.iter().all(|c| COMMON_CHARS.contains(*c))))
        .collect();
    if pairs.is_empty() {
        return 0.0;
    }
    let hits = pairs
        .iter()
        .filter(|w| other.contains(&w.iter().collect::<String>()))
        .count();
    hits as f32 / pairs.len() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t: &str) -> Suggestion {
        Suggestion::new(t)
    }

    fn joined(r: Vec<Vec<String>>) -> Vec<String> {
        r.into_iter().map(|c| c.concat()).collect()
    }

    fn no_words(_: &str) -> bool {
        false
    }

    #[test]
    fn known_word_bonus_does_not_overtake_previous_rank() {
        // 長度分數都是 1：第 2 個含已知詞（+ 0.2）仍不超過第 1 個（順位差 0.3）。
        let known = |t: &str| t.contains("台積電");
        let r = rank(
            vec![s("去公園"), s("買台積電")],
            "",
            LengthPref::Short,
            0.3,
            &[],
            0,
            &known,
        );
        assert_eq!(joined(r), ["去公園", "買台積電"]);
    }

    #[test]
    fn known_word_bonus_breaks_near_ties() {
        // 「去游泳池再游泳」比 Short 區間多 1 字（長度分數 5/6），「買台積電」排第 2（− 0.3）：
        // 沒有加分時維持模型順序，加 0.2 後超過首選。
        let sugs = || vec![s("去游泳池再游泳"), s("買台積電")];
        let known = |t: &str| t.contains("台積電");
        assert_eq!(
            joined(rank(sugs(), "", LengthPref::Short, 0.3, &[], 0, &no_words))[0],
            "去游泳池再游泳"
        );
        assert_eq!(
            joined(rank(sugs(), "", LengthPref::Short, 0.3, &[], 0, &known))[0],
            "買台積電"
        );
    }

    #[test]
    fn removes_duplicates_and_prefixes_of_higher_ranked() {
        let r = rank(
            vec![s("去公園散步"), s("去公園"), s("去公園散步"), s("吃飯")],
            "",
            LengthPref::Balanced,
            0.3,
            &[],
            0,
            &no_words,
        );
        assert_eq!(joined(r), ["去公園散步", "吃飯"]);
    }

    #[test]
    fn longer_candidate_kept_after_shorter_higher_ranked() {
        // 「去公園」排在前面時，較長的「去公園散步」不是它的前綴，仍保留。
        let r = rank(
            vec![s("去公園"), s("去公園散步再回家吃晚飯好嗎")],
            "",
            LengthPref::Short,
            0.3,
            &[],
            0,
            &no_words,
        );
        assert_eq!(joined(r), ["去公園", "去公園散步再回家吃晚飯好嗎"]);
    }

    #[test]
    fn length_preference_changes_order() {
        let short = "出去";
        let long = "一起去河濱公園騎腳踏車，然後找間餐廳吃晚餐";
        assert_eq!(
            joined(rank(
                vec![s(long), s(short)],
                "",
                LengthPref::Short,
                0.3,
                &[],
                0,
                &no_words
            ))[0],
            short
        );
        assert_eq!(
            joined(rank(
                vec![s(short), s(long)],
                "",
                LengthPref::Long,
                0.3,
                &[],
                0,
                &no_words
            ))[0],
            long
        );
    }

    #[test]
    fn history_similarity_breaks_near_ties() {
        // 「去游泳池再游泳」7 字，比 Short 區間多 1 字（長度分數 5/6）；「去圖書館」在區間內但排第 2（− 0.3）。
        // 歷史含「圖書館」時 + 0.3 × 2/3，超過首選；歷史無關時維持模型順序。
        let sugs = || vec![s("去游泳池再游泳"), s("去圖書館")];
        assert_eq!(
            joined(rank(
                sugs(),
                "上週我們在圖書館讀書",
                LengthPref::Short,
                0.3,
                &[],
                0,
                &no_words
            ))[0],
            "去圖書館"
        );
        assert_eq!(
            joined(rank(
                sugs(),
                "上週我們在公園散步",
                LengthPref::Short,
                0.3,
                &[],
                0,
                &no_words
            ))[0],
            "去游泳池再游泳"
        );
    }

    #[test]
    fn model_first_choice_stays_first_at_similar_length() {
        // 第 2 個較貼近歷史、長度也在區間內，仍不超過模型首選。
        let r = rank(
            vec![s("要開會討論"), s("我們在圖書館"), s("去吃飯")],
            "昨天我們在圖書館讀書",
            LengthPref::Balanced,
            0.3,
            &[],
            0,
            &no_words,
        );
        assert_eq!(joined(r)[0], "要開會討論");
    }

    #[test]
    fn local_candidates_do_not_push_down_model_first_choice() {
        // 前 2 個是本機候選、第 3 個是模型首選；長度分數都是 1。模型首選順位扣分 0，和本機第 1 個同分
        // （保留輸入順序），排在本機第 2 個（− 0.3）之前。
        let sugs = || vec![s("好啊"), s("可以"), s("去圖書館")];
        assert_eq!(
            joined(rank(sugs(), "", LengthPref::Short, 0.3, &[], 2, &no_words)),
            ["好啊", "去圖書館", "可以"]
        );
        // 不分組時模型首選被扣 0.6，排到最後。
        assert_eq!(
            joined(rank(sugs(), "", LengthPref::Short, 0.3, &[], 0, &no_words)),
            ["好啊", "可以", "去圖書館"]
        );
    }

    #[test]
    fn lengths_within_range_score_one() {
        for pref in [LengthPref::Short, LengthPref::Balanced, LengthPref::Long] {
            let (lo, hi) = pref.range();
            for n in lo..=hi {
                assert_eq!(length_score(&"字".repeat(n), pref), 1.0, "{pref:?} {n}");
            }
            assert!(length_score(&"字".repeat(lo - 1), pref) < 1.0);
            assert!(length_score(&"字".repeat(hi + 1), pref) < 1.0);
            assert_eq!(length_score(&"字".repeat(hi * 2), pref), 0.0);
        }
        assert_eq!(length_score("", LengthPref::Short), 0.0);
    }

    #[test]
    fn common_char_bigrams_do_not_count() {
        // 「我們」「們在」兩字都是常見字，不算；只剩「在家」。
        assert_eq!(similarity("我們在家", "我們在學校", true), 0.0);
        assert_eq!(similarity("我們在家", "他在家", true), 1.0);
        assert_eq!(similarity("我們是", "我們是", true), 0.0);
        // 學習紀錄的比對不略過常見字。
        assert_eq!(similarity("我們是", "我們是", false), 1.0);
    }

    #[test]
    fn only_last_history_chars_count() {
        let sugs = || vec![s("去游泳池再游泳"), s("去圖書館")];
        let pad = "啊".repeat(HISTORY_TAIL_CHARS);
        // 「圖書館」在最後 100 字之前，不算。
        let far = format!("圖書館{pad}");
        assert_eq!(
            joined(rank(
                sugs(),
                &far,
                LengthPref::Short,
                0.3,
                &[],
                0,
                &no_words
            ))[0],
            "去游泳池再游泳"
        );
        let near = format!("{pad}圖書館");
        assert_eq!(
            joined(rank(
                sugs(),
                &near,
                LengthPref::Short,
                0.3,
                &[],
                0,
                &no_words
            ))[0],
            "去圖書館"
        );
    }

    #[test]
    fn truncates_at_low_confidence_chunk() {
        let sug = Suggestion {
            text: "我們一起去公園散步吧".into(), // 我們一起｜去公園散｜步吧
            confidence: Some(vec![0.9, 0.2, 0.8]),
        };
        let r = rank(vec![sug], "", LengthPref::Balanced, 0.3, &[], 0, &no_words);
        assert_eq!(r, vec![vec!["我們一起".to_string()]]);

        let all_low = Suggestion {
            text: "好".into(),
            confidence: Some(vec![0.1]),
        };
        assert!(
            rank(
                vec![all_low],
                "",
                LengthPref::Balanced,
                0.3,
                &[],
                0,
                &no_words
            )
            .is_empty()
        );
    }

    fn hit(text: &str, accepted: u32, rejected: u32) -> Hit {
        Hit {
            prefix: "天氣很好".into(),
            text: text.into(),
            accepted,
            typed: 0,
            rejected,
            common: 4,
            score: 1.0,
            cloud_ok: true,
        }
    }

    #[test]
    fn learned_positive_moves_candidate_to_top() {
        let sugs = || vec![s("去游泳池"), s("去圖書館")];
        assert_eq!(
            joined(rank(sugs(), "", LengthPref::Short, 0.3, &[], 0, &no_words))[0],
            "去游泳池"
        );
        let hits = [hit("去圖書館", 1, 0)];
        assert_eq!(
            joined(rank(
                sugs(),
                "",
                LengthPref::Short,
                0.3,
                &hits,
                0,
                &no_words
            ))[0],
            "去圖書館"
        );
    }

    #[test]
    fn learned_rejected_moves_candidate_down() {
        let sugs = || vec![s("去游泳池"), s("去圖書館")];
        let hits = [hit("去游泳池", 0, 2)];
        assert_eq!(
            joined(rank(
                sugs(),
                "",
                LengthPref::Short,
                0.3,
                &hits,
                0,
                &no_words
            ))[0],
            "去圖書館"
        );
        // 選取次數不少於略過次數時不扣分。
        let hits = [hit("去游泳池", 2, 2)];
        assert_eq!(
            joined(rank(
                sugs(),
                "",
                LengthPref::Short,
                0.3,
                &hits,
                0,
                &no_words
            ))[0],
            "去游泳池"
        );
    }

    #[test]
    fn drops_blank_suggestions() {
        assert!(
            rank(
                vec![s("  ")],
                "",
                LengthPref::Balanced,
                0.3,
                &[],
                0,
                &no_words
            )
            .is_empty()
        );
    }
}
