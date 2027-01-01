//! 用 repo 內的真實詞庫（data/bpmf，來自 McBopomofo）驗證注音組句。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use hiime_core::engine::bopomofo::{BopomofoEngine, Dictionary};
use hiime_core::engine::{Engine, EngineResponse, Key};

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

/// 關聯字詞：只從詞的邊界開始比對，虛字與片段不列。
#[test]
fn associations_from_real_dictionary() {
    use hiime_core::assoc::AssocIndex;
    use hiime_core::words::{WordFilter, WordList};

    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let mut dict = Dictionary::load(&data.join("bpmf/mcbopomofo-data.txt")).expect("載入注音詞庫");
    let words = data.join("words");
    let filter = WordFilter::load(&words).expect("載入拒收清單");
    dict.add_candidate_words(&WordList::load_builtin(&words, &filter).expect("載入內建詞語"));
    let index = AssocIndex::from_dictionary(&dict);
    let rests = |typed: &str| -> Vec<String> {
        let found = index.completions(typed, 5);
        found.into_iter().map(|(_, r)| r.to_string()).collect()
    };
    assert_eq!(rests("今天下午的會議"), ["室", "廳", "記錄", "桌"]);
    assert_eq!(rests("我們明天要開會"), ["地點", "時間"]);
    assert_eq!(rests("我想買台積"), ["電", "公司"]);
    assert!(rests("今天下午的").is_empty());
    let single = rests("會");
    assert!(single.contains(&"議".to_string()), "{single:?}");
    for fragment in ["的", "出", "在", "是"] {
        assert!(!single.contains(&fragment.to_string()), "{single:?}");
    }
}

/// 學到的詞組不動到剛好含有同樣字的正確句子，真正的錯字照樣改；學的那一句自己一定對得上。
#[test]
fn learned_phrases_respect_word_boundaries() {
    use hiime_core::correct::{FixHabits, PhraseSet, auto_fixes, fix_phrase, local_fixes};
    use hiime_core::engine::{Alt, AltKind, FixSlot};

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bpmf/mcbopomofo-data.txt");
    let phrases = PhraseSet::from_dictionary(&Dictionary::load(&path).unwrap());
    // (AI 斷好的句子, 原本打的字, 改成的字, 該改的句子, 不該改的句子)
    type Case<'a> = (&'a str, char, char, &'a [&'a str], &'a [&'a str]);
    let cases: [Case; 7] = [
        (
            "我/已經/收到/信/了",
            '以',
            '已',
            &["他以經走了", "我以經常常去"],
            &["所以經常這樣", "可以經過這裡"],
        ),
        (
            "我/正在/開會",
            '再',
            '在',
            &["他正再吃飯", "他正再說話"],
            &["反正再說吧"],
        ),
        (
            "他/在/公司/應該/很/忙",
            '因',
            '應',
            &["你因該知道"],
            &["原因該怎麼說"],
        ),
        (
            "我們/明天/去/台北",
            '門',
            '們',
            &["我門走吧"],
            &["他在我門口等"],
        ),
        (
            "我/明天/在家/工作",
            '再',
            '在',
            &["他再家休息", "明天再家"],
            &["他想再家教一年"],
        ),
        ("我們/再/開/一次/會", '在', '再', &[], &["我們在開會"]),
        ("會議/紀錄/已/寄/出", '以', '已', &[], &[]),
    ];
    for (words, wrong, right, good, bad) in cases {
        let words: Vec<String> = words.split('/').map(String::from).collect();
        let sentence = words.concat();
        let at = sentence.chars().position(|c| c == right).unwrap();
        let mut habit = fix_phrase(&words, at, wrong, &phrases).unwrap();
        println!("{} → {}", habit.from, habit.to);
        habit.accepted = 3;
        let mut habits = FixHabits::default();
        habits.insert(habit);
        let check = |text: &str| {
            let start = text.chars().position(|c| c == wrong).unwrap();
            let slots = [FixSlot {
                start,
                text: wrong.into(),
                alts: vec![Alt {
                    text: right.into(),
                    kind: AltKind::Homophone,
                }],
            }];
            let auto = auto_fixes(text, &slots, &[], &habits, &phrases, true).len();
            let none = FixHabits::default();
            let marked = |h| local_fixes(text, &slots, &phrases, &PhraseSet::default(), h);
            (auto, marked(&habits) == marked(&none))
        };
        let typed: String = sentence
            .chars()
            .enumerate()
            .map(|(i, c)| if i == at { wrong } else { c })
            .collect();
        for text in good.iter().copied().chain([typed.as_str()]) {
            assert_eq!(check(text).0, 1, "{text}");
        }
        for text in bad {
            assert_eq!(check(text), (0, true), "{text}");
        }
    }
}

const TONES: [char; 4] = ['ˊ', 'ˇ', 'ˋ', '˙'];

/// 直接從詞庫檔讀出單一音節讀音與它的詞，不經過引擎。詞庫也收單獨的聲調符號，鍵盤打不出來，略過。
fn single_readings(text: &str) -> HashMap<&str, HashSet<&str>> {
    let mut out: HashMap<&str, HashSet<&str>> = HashMap::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let [reading, phrase, _] = fields[..]
            && !reading.starts_with(['#', '_'])
            && !reading.starts_with(TONES)
            && !reading.contains('-')
            && !phrase.starts_with("MACRO@")
        {
            out.entry(reading).or_default().insert(phrase);
        }
    }
    out
}

/// `symbols` 中的一個，或空著。
fn slot(symbols: &str) -> Vec<String> {
    let symbols = symbols.chars().map(String::from);
    std::iter::once(String::new()).chain(symbols).collect()
}

/// 鍵盤打得出來的所有拼寫（聲母、介音、韻母都可以空著，但不全空）。
fn all_spellings() -> Vec<String> {
    let mut out = Vec::new();
    for initial in slot("ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙ") {
        for medial in slot("ㄧㄨㄩ") {
            for final_ in slot("ㄚㄛㄜㄝㄞㄟㄠㄡㄢㄣㄤㄥㄦ") {
                out.push(format!("{initial}{medial}{final_}"));
            }
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

/// 用大千鍵盤打出 `reading`（一聲以 Space 完成），回傳引擎的回應。
fn type_reading(engine: &mut BopomofoEngine, reading: &str) -> EngineResponse {
    const SYMBOLS: &str =
        "ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙㄧㄨㄩㄚㄛㄜㄝㄞㄟㄠㄡㄢㄣㄤㄥㄦˊˇˋ˙";
    const KEYS: &str = "1qaz2wsxedcrfv5tgbyhnujm8ik,9ol.0p;/-6347";
    let keys: HashMap<char, char> = SYMBOLS.chars().zip(KEYS.chars()).collect();
    engine.reset();
    let mut last = EngineResponse::default();
    for symbol in reading.chars() {
        last = engine.handle_key(Key::Char(keys[&symbol]));
    }
    if !reading.ends_with(TONES) {
        last = engine.handle_key(Key::Space);
    }
    last
}

/// 打完的音節組成哪個讀音的詞（以候選清單比對）；留紅字時回傳 `None`。
fn composed_candidates(engine: &mut BopomofoEngine, typed: &str) -> Option<HashSet<String>> {
    let r = type_reading(engine, typed);
    if let Some(range) = engine.dead_code() {
        assert_eq!(range, (0, typed.chars().count()), "{typed}");
        assert_eq!(r.preedit, typed, "紅字照打的顯示");
        assert_eq!(engine.composed_text(), "", "{typed}");
        return None;
    }
    let list = engine.handle_key(Key::Down).candidates;
    assert!(!list.is_empty(), "{typed}");
    Some(list.into_iter().collect())
}

#[test]
fn misspelled_syllables_with_real_dictionary() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bpmf/mcbopomofo-data.txt");
    let text = std::fs::read_to_string(&path).unwrap();
    let readings = single_readings(&text);
    let mut engine = BopomofoEngine::new(Dictionary::parse(&text));
    let corrected = [
        ("ㄐㄩㄜˊ", "ㄐㄩㄝˊ"),
        ("ㄩㄜˋ", "ㄩㄝˋ"),
        ("ㄈㄨㄥ", "ㄈㄥ"),
        ("ㄅㄨㄛ", "ㄅㄛ"),
        ("ㄋㄨㄟˋ", "ㄋㄟˋ"),
        ("ㄐㄨㄚ", "ㄐㄧㄚ"),
        ("ㄐㄠˋ", "ㄐㄧㄠˋ"),
        // 不合一般拼寫、但詞庫有的讀音不改。
        ("ㄧㄜˋ", "ㄧㄜˋ"),
    ];
    for (typed, expected) in corrected {
        let got = composed_candidates(&mut engine, typed);
        let want = readings[expected].iter().map(|p| p.to_string()).collect();
        assert_eq!(got, Some(want), "{typed}");
    }
    let ambiguous = [
        "ㄅㄨㄥ",
        "ㄅㄨㄥˊ",
        "ㄕㄩ",
        "ㄕㄧ",
        "ㄐㄨ",
        "ㄐㄨㄢˋ",
        "ㄐㄨㄜˊ",
        "ㄌㄨㄜˋ",
        "ㄌㄨㄜ",
        "ㄖㄧ",
        "ㄖㄩ",
        "ㄉㄨㄚˋ",
    ];
    let wrong_tone = ["ㄅㄧㄥˊ", "ㄇㄧㄣˋ", "ㄋㄧㄤˇ", "ㄋㄩㄝˊ"];
    for typed in ambiguous.into_iter().chain(wrong_tone) {
        assert_eq!(composed_candidates(&mut engine, typed), None, "{typed}");
    }
    // 唯一的拼寫 ㄐㄩㄝ 沒有輕聲：留紅字，再按二聲才改。
    assert_eq!(composed_candidates(&mut engine, "ㄐㄩㄜ˙"), None);
    engine.handle_key(Key::Char('6'));
    assert_eq!(engine.dead_code(), None);
    let got: HashSet<String> = engine
        .handle_key(Key::Down)
        .candidates
        .into_iter()
        .collect();
    let want = readings["ㄐㄩㄝˊ"].iter().map(|p| p.to_string()).collect();
    assert_eq!(got, want);
}

/// 所有拼寫與聲調的組合：詞庫有的讀音照打的組字，只有聲調不對的都留紅字、不改拼寫。
#[test]
fn known_spellings_are_never_changed() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bpmf/mcbopomofo-data.txt");
    let text = std::fs::read_to_string(&path).unwrap();
    let readings = single_readings(&text);
    let spellings: HashSet<&str> = readings.keys().map(|r| r.trim_end_matches(TONES)).collect();
    let mut engine = BopomofoEngine::new(Dictionary::parse(&text));
    let (mut known, mut wrong_tone) = (0, 0);
    for spelling in all_spellings() {
        if !spellings.contains(spelling.as_str()) {
            continue;
        }
        for tone in slot("ˊˇˋ˙") {
            let typed = format!("{spelling}{tone}");
            let got = composed_candidates(&mut engine, &typed);
            let want = readings
                .get(typed.as_str())
                .map(|l| l.iter().map(|p| p.to_string()).collect());
            assert_eq!(got, want, "{typed}");
            match want {
                Some(_) => known += 1,
                None => wrong_tone += 1,
            }
        }
    }
    assert_eq!(known, readings.len(), "詞庫的每個讀音都打過");
    assert!(wrong_tone > 0);
}

/// 所有不合法的拼寫：改成的讀音在詞庫中、聲調和打的相同，而且各聲調改成同一個拼寫；
/// 這個拼寫沒有的聲調留紅字。
#[test]
fn corrected_spelling_does_not_depend_on_tone() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bpmf/mcbopomofo-data.txt");
    let text = std::fs::read_to_string(&path).unwrap();
    let readings = single_readings(&text);
    let spellings: HashSet<&str> = readings.keys().map(|r| r.trim_end_matches(TONES)).collect();
    let mut engine = BopomofoEngine::new(Dictionary::parse(&text));
    let to_words =
        |l: &HashSet<&str>| -> HashSet<String> { l.iter().map(|p| p.to_string()).collect() };
    let mut corrected = 0;
    for spelling in all_spellings() {
        if spellings.contains(spelling.as_str()) {
            continue;
        }
        let results: Vec<(String, Option<HashSet<String>>)> = slot("ˊˇˋ˙")
            .into_iter()
            .map(|tone| {
                let got = composed_candidates(&mut engine, &format!("{spelling}{tone}"));
                (tone, got)
            })
            .collect();
        if results.iter().all(|(_, got)| got.is_none()) {
            continue;
        }
        // 每個聲調的結果都和 `target` 在該聲調的詞相同（沒有這個讀音就是紅字）。
        let targets: Vec<&&str> = spellings
            .iter()
            .filter(|target| {
                results.iter().all(|(tone, got)| {
                    let want = readings.get(format!("{target}{tone}").as_str());
                    *got == want.map(to_words)
                })
            })
            .collect();
        assert_eq!(targets.len(), 1, "{spelling} 改成 {targets:?}");
        corrected += results.iter().filter(|(_, got)| got.is_some()).count();
    }
    assert!(corrected > 0);
}
