//! 多個續寫的取捨：信心截斷、排序、去重。

use super::Suggestion;
use super::segment::segment;
use crate::config::LengthPref;
use crate::learn::{Hit, clip};

/// 回傳排序後、已分段的候選（每個候選是一串 chunk）。
///
/// 1. 分段；有分段信心時，從第一個低於 `min_confidence` 的段落起截斷。
/// 2. 排序分數 = 長度偏好分數 + 0.5 × 與歷史的相似度 + 平均信心（有才算）− 0.05 × 模型給的順位
///    + 0.8 × 與學習紀錄（`hits` 中正向的）的最大相似度；和略過次數多於正向次數的紀錄相同時 − 0.5。
/// 3. 去掉重複的候選，以及是更高排名候選前綴的候選。
pub fn rank(
    suggestions: Vec<Suggestion>,
    history: &str,
    pref: LengthPref,
    min_confidence: f32,
    hits: &[Hit],
) -> Vec<Vec<String>> {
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
            let score = length_score(&text, pref) + 0.5 * similarity(&text, history) + conf_mean
                - 0.05 * i as f32
                + learned_score(&text, hits);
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
        .map(|h| similarity(text, &h.text))
        .fold(0.0, f32::max);
    let rejected = hits
        .iter()
        .any(|h| h.rejected > h.accepted + h.typed && h.text == clip(text));
    0.8 * best - if rejected { 0.5 } else { 0.0 }
}

/// 長度越接近偏好的目標字數，分數越接近 1。
fn length_score(text: &str, pref: LengthPref) -> f32 {
    let target = match pref {
        LengthPref::Short => 4.0,
        LengthPref::Balanced => 10.0,
        LengthPref::Long => 25.0,
    };
    let len = text.chars().count() as f32;
    1.0 - ((len - target).abs() / target).min(1.0)
}

/// 候選的相鄰字對（bigram）有多少比例出現在歷史中，0..=1。
fn similarity(text: &str, history: &str) -> f32 {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 2 {
        return 0.0;
    }
    let pairs = chars.windows(2);
    let total = pairs.len() as f32;
    let hits = pairs
        .filter(|w| history.contains(&w.iter().collect::<String>()))
        .count() as f32;
    hits / total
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

    #[test]
    fn removes_duplicates_and_prefixes_of_higher_ranked() {
        let r = rank(
            vec![s("去公園散步"), s("去公園"), s("去公園散步"), s("吃飯")],
            "",
            LengthPref::Balanced,
            0.3,
            &[],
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
                &[]
            ))[0],
            short
        );
        assert_eq!(
            joined(rank(
                vec![s(short), s(long)],
                "",
                LengthPref::Long,
                0.3,
                &[]
            ))[0],
            long
        );
    }

    #[test]
    fn history_similarity_breaks_ties() {
        let r = rank(
            vec![s("去游泳池"), s("去圖書館")],
            "上週我們在圖書館讀書",
            LengthPref::Short,
            0.3,
            &[],
        );
        assert_eq!(joined(r)[0], "去圖書館");
    }

    #[test]
    fn truncates_at_low_confidence_chunk() {
        let sug = Suggestion {
            text: "我們一起去公園散步吧".into(), // 我們一起｜去公園散｜步吧
            confidence: Some(vec![0.9, 0.2, 0.8]),
        };
        let r = rank(vec![sug], "", LengthPref::Balanced, 0.3, &[]);
        assert_eq!(r, vec![vec!["我們一起".to_string()]]);

        let all_low = Suggestion {
            text: "好".into(),
            confidence: Some(vec![0.1]),
        };
        assert!(rank(vec![all_low], "", LengthPref::Balanced, 0.3, &[]).is_empty());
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
            joined(rank(sugs(), "", LengthPref::Short, 0.3, &[]))[0],
            "去游泳池"
        );
        let hits = [hit("去圖書館", 1, 0)];
        assert_eq!(
            joined(rank(sugs(), "", LengthPref::Short, 0.3, &hits))[0],
            "去圖書館"
        );
    }

    #[test]
    fn learned_rejected_moves_candidate_down() {
        let sugs = || vec![s("去游泳池"), s("去圖書館")];
        let hits = [hit("去游泳池", 0, 2)];
        assert_eq!(
            joined(rank(sugs(), "", LengthPref::Short, 0.3, &hits))[0],
            "去圖書館"
        );
        // 選取次數不少於略過次數時不扣分。
        let hits = [hit("去游泳池", 2, 2)];
        assert_eq!(
            joined(rank(sugs(), "", LengthPref::Short, 0.3, &hits))[0],
            "去游泳池"
        );
    }

    #[test]
    fn drops_blank_suggestions() {
        assert!(rank(vec![s("  ")], "", LengthPref::Balanced, 0.3, &[]).is_empty());
    }
}
