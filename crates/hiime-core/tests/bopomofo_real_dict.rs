//! 用 repo 內的真實詞庫（data/bpmf，來自 McBopomofo）驗證注音組句。

use std::path::Path;

use hiime_core::engine::bopomofo::{BopomofoEngine, Dictionary};
use hiime_core::engine::{Engine, Key};

#[test]
fn su3cl3_composes_nihao() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bpmf/mcbopomofo-data.txt");
    let dict = Dictionary::load(&path).expect("載入 data/bpmf/mcbopomofo-data.txt");
    let mut engine = BopomofoEngine::new(dict);
    for c in "su3cl3".chars() {
        engine.handle_key(Key::Char(c));
    }
    assert_eq!(engine.handle_key(Key::Enter).commit, "你好");
}

/// 加入詞語檔的「台泥」後，注音打得出來，錯字修正也不標它。
#[test]
fn added_word_composes_and_is_not_flagged() {
    use hiime_core::correct::{FixHabits, PhraseSet, local_fixes};
    use hiime_core::engine::bopomofo::USER_WORD_SCORE;
    use hiime_core::words::{WordFilter, WordList};

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bpmf/mcbopomofo-data.txt");
    let mut dict = Dictionary::load(&path).expect("載入 data/bpmf/mcbopomofo-data.txt");
    dict.add_words(
        &WordList::parse("台泥\n", &WordFilter::default()),
        USER_WORD_SCORE,
    );
    let phrases = PhraseSet::from_dictionary(&dict);
    assert!(phrases.contains("台泥"));
    let mut engine = BopomofoEngine::new(dict);
    // ㄊㄞˊ ㄋㄧˊ
    for c in "w96su6".chars() {
        engine.handle_key(Key::Char(c));
    }
    let composed = engine.composed_text();
    assert_eq!(composed, "台泥");
    let fixes = local_fixes(
        &composed,
        &engine.fix_slots(),
        &phrases,
        &PhraseSet::default(),
        &FixHabits::default(),
    );
    assert!(fixes.is_empty(), "{fixes:?}");
}

/// 內建詞語只當候選：「久元」不搶走預設組句的「九元」，但叫候選看得到；打出「台尼」時錯字修正提示「尼→泥」，
/// 選「台泥」後錯字修正也不標它。
#[test]
fn candidate_words_do_not_change_default_composition() {
    use hiime_core::correct::{FixHabits, PhraseSet, local_fixes};
    use hiime_core::words::{WordFilter, WordList};

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bpmf/mcbopomofo-data.txt");
    let mut dict = Dictionary::load(&path).expect("載入 data/bpmf/mcbopomofo-data.txt");
    dict.add_candidate_words(&WordList::parse("久元\n台泥\n", &WordFilter::default()));
    let phrases = PhraseSet::from_dictionary(&dict);
    assert!(phrases.contains("台泥"));
    let mut engine = BopomofoEngine::new(dict);
    // 打完 `keys` 後的組句、錯字修正（起點, 改成）與候選。
    let mut candidates = |keys: &str| {
        engine.reset();
        for c in keys.chars() {
            engine.handle_key(Key::Char(c));
        }
        let composed = engine.composed_text();
        let fixes: Vec<(usize, String)> = local_fixes(
            &composed,
            &engine.fix_slots(),
            &phrases,
            &PhraseSet::default(),
            &FixHabits::default(),
        )
        .into_iter()
        .map(|c| (c.fix.start, c.fix.to))
        .collect();
        (composed, fixes, engine.handle_key(Key::Down).candidates)
    };
    // ㄐㄧㄡˇ ㄩㄢˊ：預設仍是「九元」，也不被標成「久元」。
    let (composed, fixes, list) = candidates("ru.3m06");
    assert_eq!(composed, "九元");
    assert!(fixes.is_empty(), "{fixes:?}");
    assert!(list.iter().any(|c| c == "久元"), "{list:?}");
    // ㄊㄞˊ ㄋㄧˊ：預設組句不變，但錯字修正提示「尼→泥」；候選有「台泥」，選了之後固定。
    let (composed, fixes, list) = candidates("w96su6");
    assert_eq!(composed, "台尼");
    assert_eq!(fixes, [(1, "泥".to_string())]);
    let index = list.iter().position(|c| c == "台泥").expect("候選有台泥");
    engine.handle_key(Key::Select(index));
    let composed = engine.composed_text();
    assert_eq!(composed, "台泥");
    let fixes = local_fixes(
        &composed,
        &engine.fix_slots(),
        &phrases,
        &PhraseSet::default(),
        &FixHabits::default(),
    );
    assert!(fixes.is_empty(), "{fixes:?}");
}
