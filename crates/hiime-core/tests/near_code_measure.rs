//! 用真實字根表與注音詞庫量測錯字修正「差一個字根」與「ㄣ／ㄥ 不分」候選的誤標率、抓到率與按鍵耗時
//! （字根表不在 repo 內，平常不跑）：
//!
//! ```text
//! HIIME_CIN_TABLE=<.cin 路徑> cargo test --release -p hiime-core --test near_code_measure -- --ignored --nocapture
//! ```
//!
//! 語料是 [`CORPUS_COMMIT`] 時的 docs/design.md、README.zh-Hant.md、data/SOURCES.md 中連續 2 字以上的漢字
//! （重複的只算一次），固定版本才能比較前後的數字。用正式的引擎打出來再判斷。只印統計與文字，不印碼。
//!
//! 送出過的文字會進學習紀錄；另外量學習紀錄裡已有這些片段（或打錯的句子）時還會標多少。
//!
//! 補救模式（查不到字時按 Space 列出差一個字根的字）另外取樣：打錯一鍵後查不到字的碼，量正確字的排名。
//!
//! 差一個字根的測試先拿掉 ㄣ／ㄥ 不分的候選，數字不受它影響；ㄣ／ㄥ 不分的測試比較拿掉它前後。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hiime_core::config::Config;
use hiime_core::correct::{Choice, FixHabits, PhraseSet, local_fixes, split_words};
use hiime_core::engine::bopomofo::fuzzy::{near_syllables, swap_nasal};
use hiime_core::engine::bopomofo::{BopomofoEngine, Dictionary, Homophones};
use hiime_core::engine::cin::{CinEngine, CinTable};
use hiime_core::engine::{AltKind, Engine, Fix, FixSlot, Key};
use hiime_core::learn::{LearnStore, Signal};
use hiime_core::session::{Modifiers, Session};

/// 加入這些候選之前的版本。
const CORPUS_COMMIT: &str = "defd6f1";

struct Setup {
    engine: CinEngine,
    homophones: Arc<Homophones>,
    phrases: PhraseSet,
    /// 字根鍵。
    keys: Vec<char>,
    /// 碼 → 第一個字。
    first: HashMap<String, String>,
    /// 字 → 打它的碼：優先用它排第一的碼，再來是最短的。
    codes: HashMap<char, String>,
    /// 每個字都打得出來的語料片段。
    corpus: Vec<String>,
    words: Readings,
    bopomofo: BopomofoEngine,
}

/// 注音詞庫的讀音與詞。
struct Readings {
    /// 讀音（音節以 `-` 連接）→ 詞。
    by_reading: HashMap<String, HashSet<String>>,
    /// 詞 → 各讀音與分數。
    by_word: HashMap<String, Vec<(String, f64)>>,
}

impl Readings {
    fn parse(text: &str) -> Self {
        let mut by_reading: HashMap<String, HashSet<String>> = HashMap::new();
        let mut by_word: HashMap<String, Vec<(String, f64)>> = HashMap::new();
        for line in text.lines().filter(|l| !l.starts_with(['#', '_'])) {
            let mut fields = line.split_whitespace();
            let (Some(reading), Some(word), Some(score)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let (reading, word) = (reading.to_string(), word.to_string());
            let score = score.parse().unwrap();
            by_word
                .entry(word.clone())
                .or_default()
                .push((reading.clone(), score));
            by_reading.entry(reading).or_default().insert(word);
        }
        Self {
            by_reading,
            by_word,
        }
    }

    /// 把 `reading` 的一個音節換成聲調、捲舌音不同的近音後，是否查得到 `text`。
    fn is_tone_or_retroflex(&self, reading: &str, text: &str) -> bool {
        let syllables: Vec<&str> = reading.split('-').collect();
        (0..syllables.len()).any(|i| {
            near_syllables(syllables[i]).iter().any(|near| {
                let mut changed = syllables.clone();
                changed[i] = near;
                let words = self.by_reading.get(&changed.join("-"));
                words.is_some_and(|w| w.contains(text))
            })
        })
    }

    /// 拿掉 ㄣ／ㄥ 不分的候選（聲調、捲舌音查不到的近音候選）：加入這種候選之前的樣子。
    /// `readings` 給一個位置可能的讀音（破音字有多個）。
    fn without_nasal(
        &self,
        slots: &[FixSlot],
        readings: impl Fn(&FixSlot) -> Vec<String>,
    ) -> Vec<FixSlot> {
        let mut slots = slots.to_vec();
        for s in &mut slots {
            let all = readings(s);
            let near = |text: &str| all.iter().any(|r| self.is_tone_or_retroflex(r, text));
            s.alts
                .retain(|a| a.kind != AltKind::NearHomophone || near(&a.text));
        }
        slots
    }

    /// 字根表位置上單字的讀音。
    fn of_char(&self, slot: &FixSlot) -> Vec<String> {
        let all = self.by_word.get(&slot.text).into_iter().flatten();
        all.map(|(r, _)| r.clone()).collect()
    }

    /// 打出 `text` 的音節：用詞庫斷詞，每個詞取分數最高的讀音。
    fn syllables(&self, text: &str, phrases: &PhraseSet) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for word in split_words(text, phrases) {
            let all = self.by_word.get(&word)?.iter();
            let (reading, _) = all.max_by(|a, b| a.1.total_cmp(&b.1))?;
            out.extend(reading.split('-').map(String::from));
        }
        Some(out)
    }
}

fn is_han(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn setup() -> Setup {
    let table = std::env::var("HIIME_CIN_TABLE").expect("設定 HIIME_CIN_TABLE 為 .cin 路徑");
    let text = std::fs::read_to_string(&table).expect("讀取字根表");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dict_text =
        std::fs::read_to_string(root.join("data/bpmf/mcbopomofo-data.txt")).expect("載入詞庫");
    let dict = Dictionary::parse(&dict_text);

    let entries = |section: &str| -> Vec<(String, String)> {
        text.lines()
            .map(str::trim)
            .skip_while(|l| l.split_whitespace().ne([section, "begin"]))
            .skip(1)
            .take_while(|l| l.split_whitespace().ne([section, "end"]))
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| l.split_once(char::is_whitespace))
            .map(|(k, v)| (k.to_string(), v.trim().to_string()))
            .collect()
    };
    let keys = entries("%keyname")
        .iter()
        .filter_map(|(k, _)| k.chars().next())
        .collect();
    let chardef = entries("%chardef");
    let mut first: HashMap<String, String> = HashMap::new();
    for (code, ch) in &chardef {
        first.entry(code.clone()).or_insert_with(|| ch.clone());
    }
    let mut ranked: HashMap<char, (bool, usize, String)> = HashMap::new();
    for (code, ch) in &chardef {
        let mut chars = ch.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            continue;
        };
        let rank = (first[code] != *ch, code.chars().count());
        let better = ranked.get(&c).is_none_or(|(a, b, _)| rank < (*a, *b));
        if better {
            ranked.insert(c, (rank.0, rank.1, code.clone()));
        }
    }
    let codes: HashMap<char, String> = ranked.into_iter().map(|(c, r)| (c, r.2)).collect();

    let mut seen = HashSet::new();
    let mut corpus = Vec::new();
    for file in ["docs/design.md", "README.zh-Hant.md", "data/SOURCES.md"] {
        let out = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["show", &format!("{CORPUS_COMMIT}:{file}")])
            .output()
            .expect("執行 git");
        assert!(out.status.success(), "讀不到 {CORPUS_COMMIT} 的 {file}");
        let text = String::from_utf8(out.stdout).unwrap();
        for piece in text.split(|c| !is_han(c)) {
            if piece.chars().count() >= 2
                && piece.chars().all(|c| codes.contains_key(&c))
                && seen.insert(piece.to_string())
            {
                corpus.push(piece.to_string());
            }
        }
    }
    let homophones = Arc::new(Homophones::from_dictionary(&dict));
    let engine = CinEngine::new(CinTable::load(&PathBuf::from(table)).expect("載入字根表"))
        .buffered(true)
        .homophones(Some(homophones.clone()));
    Setup {
        engine,
        homophones,
        phrases: PhraseSet::from_dictionary(&dict),
        keys,
        first,
        codes,
        corpus,
        words: Readings::parse(&dict_text),
        bopomofo: BopomofoEngine::new(dict),
    }
}

impl Setup {
    /// 依序打出（碼, 字），回傳可修正的位置。不是第一個候選的字用索引選，和實際使用一樣不列入修正。
    fn type_all(&mut self, input: &[(String, String)]) -> Vec<FixSlot> {
        self.engine.reset();
        for (code, ch) in input {
            let mut candidates = Vec::new();
            for key in code.chars() {
                candidates = self.engine.handle_key(Key::Char(key)).candidates;
            }
            let i = candidates.iter().position(|c| c == ch).expect("打得出來");
            self.engine
                .handle_key(if i == 0 { Key::Space } else { Key::Select(i) });
        }
        self.engine.fix_slots()
    }

    fn input(&self, text: &str) -> Vec<(String, String)> {
        text.chars()
            .map(|c| (self.codes[&c].clone(), c.to_string()))
            .collect()
    }

    /// 用注音打出 `syllables`，回傳組好的句子與可修正的位置。
    fn type_bopomofo(&mut self, syllables: &[String]) -> (String, Vec<FixSlot>) {
        self.bopomofo.reset();
        for key in syllables.iter().flat_map(|s| bopomofo_keys(s)) {
            self.bopomofo.handle_key(key);
        }
        (self.bopomofo.composed_text(), self.bopomofo.fix_slots())
    }

    /// 能用注音原樣組出來的片段與它的音節；組成別的字的不算。
    fn bopomofo_corpus(&mut self) -> Vec<(String, Vec<String>)> {
        let mut out = Vec::new();
        for text in self.corpus.clone() {
            let Some(syllables) = self.words.syllables(&text, &self.phrases) else {
                continue;
            };
            if self.type_bopomofo(&syllables).0 == text {
                out.push((text, syllables));
            }
        }
        out
    }

    /// 拿掉 ㄣ／ㄥ 不分的候選：字根表的位置。
    fn cin_without_nasal(&self, slots: &[FixSlot]) -> Vec<FixSlot> {
        self.words.without_nasal(slots, |s| self.words.of_char(s))
    }

    /// 同上，注音的位置；`syllables` 是打的音節，一個音節一個字。
    fn bopomofo_without_nasal(&self, slots: &[FixSlot], syllables: &[String]) -> Vec<FixSlot> {
        self.words.without_nasal(slots, |s| {
            vec![syllables[s.start..s.start + s.text.chars().count()].join("-")]
        })
    }

    fn fixes(&self, composed: &str, slots: &[FixSlot]) -> Vec<Choice> {
        self.fixes_with(composed, slots, &PhraseSet::default())
    }

    fn fixes_with(&self, composed: &str, slots: &[FixSlot], learned: &PhraseSet) -> Vec<Choice> {
        let habits = FixHabits::default();
        local_fixes(composed, slots, &self.phrases, learned, &habits)
    }
}

/// 打出一個音節的按鍵（大千配置）。
fn bopomofo_keys(syllable: &str) -> Vec<Key> {
    const PHONES: &str =
        "ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙㄧㄨㄩㄚㄛㄜㄝㄞㄟㄠㄡㄢㄣㄤㄥㄦˊˇˋ˙";
    const KEYS: &str = "1qaz2wsxedcrfv5tgbyhnujm8ik,9ol.0p;/-6347";
    let key = |c: char| {
        KEYS.chars()
            .nth(PHONES.chars().position(|p| p == c).unwrap())
    };
    let mut keys: Vec<Key> = syllable
        .chars()
        .map(|c| Key::Char(key(c).unwrap()))
        .collect();
    if !syllable.ends_with(['ˊ', 'ˇ', 'ˋ', '˙']) {
        keys.push(Key::Space);
    }
    keys
}

/// xorshift64：固定種子，每次的亂數相同。回傳 0..n 的亂數。
fn random_source() -> impl FnMut(usize) -> usize {
    let mut seed: u64 = 20261229;
    move |n| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    }
}

const KINDS: [&str; 4] = ["換一鍵", "多一鍵", "少一鍵", "相鄰對調"];

/// 隨機打錯一鍵，回傳打錯方式（[`KINDS`] 的索引）與打出的碼；抽到第一鍵和前一鍵對調時回傳 `None`。
fn mistype(
    code: &str,
    keys: &[char],
    random: &mut impl FnMut(usize) -> usize,
) -> Option<(usize, String)> {
    let mut code: Vec<char> = code.chars().collect();
    let i = random(code.len());
    let key = keys[random(keys.len())];
    let kind = random(KINDS.len());
    match kind {
        0 => code[i] = key,
        1 => code.insert(random(code.len() + 1), key),
        2 => {
            code.remove(i);
        }
        _ if i > 0 => code.swap(i - 1, i),
        _ => return None,
    }
    Some((kind, code.into_iter().collect()))
}

/// 拿掉差一個字根的候選：加入這種候選之前的樣子。
fn without_near_code(slots: &[FixSlot]) -> Vec<FixSlot> {
    let mut slots = slots.to_vec();
    for s in &mut slots {
        s.alts.retain(|a| a.kind != AltKind::NearCode);
    }
    slots
}

fn is_near_code(slots: &[FixSlot], fix: &Fix) -> bool {
    slots
        .iter()
        .filter(|s| s.start == fix.start)
        .flat_map(|s| &s.alts)
        .any(|a| a.text == fix.to && a.kind == AltKind::NearCode)
}

/// 只有 `text` 送出過的學習紀錄。
fn sent(text: &str) -> PhraseSet {
    let mut learned = PhraseSet::default();
    learned.add(text);
    learned
}

fn all_fixes(choices: &[Choice]) -> impl Iterator<Item = &Fix> {
    choices
        .iter()
        .flat_map(|c| std::iter::once(&c.fix).chain(&c.alt))
}

#[test]
#[ignore = "需要真實字根表（HIIME_CIN_TABLE）"]
fn false_marks_on_correct_text() {
    let mut s = setup();
    let (mut all, mut near, mut before, mut lost) = (0, 0, 0, 0);
    let mut samples = Vec::new();
    for text in s.corpus.clone() {
        let slots = s.type_all(&s.input(&text));
        let slots = s.cin_without_nasal(&slots);
        let old = s.fixes(&text, &without_near_code(&slots));
        let new = s.fixes(&text, &slots);
        before += usize::from(!old.is_empty());
        all += usize::from(!new.is_empty());
        lost += usize::from(!old.is_empty() && new.is_empty());
        let found: Vec<String> = all_fixes(&new)
            .filter(|f| is_near_code(&slots, f))
            .map(|f| format!("{text}：{}→{}", f.from, f.to))
            .collect();
        near += usize::from(!found.is_empty());
        samples.extend(found);
    }
    let n = s.corpus.len();
    let rate = |x: usize| format!("{x}（{:.1}%）", 100.0 * x as f64 / n as f64);
    println!("正確片段 {n}");
    println!("被標示：加入前 {}，加入後 {}", rate(before), rate(all));
    println!("其中差一個字根的 {}；原本有標、現在沒標 {lost}", rate(near));
    println!("{}", samples.join("\n"));
}

#[test]
#[ignore = "需要真實字根表（HIIME_CIN_TABLE）"]
fn catch_rate_of_one_key_typos() {
    const SAMPLES: usize = 6000;
    let mut s = setup();
    let mut random = random_source();
    let (mut caught, mut before, mut main) = (0, 0, 0);
    // 每種打錯方式的（次數, 標出正確的字的次數）。
    let mut by_kind = [(0, 0); KINDS.len()];
    let mut done = 0;
    while done < SAMPLES {
        let text = &s.corpus[random(s.corpus.len())];
        let mut input = s.input(text);
        let at = random(input.len());
        let right = input[at].1.clone();
        // 隨機打錯一鍵；打出來沒有字、還是同一個字或不是漢字就重抽。少一鍵幾乎都打得出字，所以佔比較高。
        let Some((kind, code)) = mistype(&input[at].0, &s.keys, &mut random) else {
            continue;
        };
        let Some(wrong) = s.first.get(&code) else {
            continue;
        };
        if *wrong == right || !wrong.chars().all(is_han) {
            continue;
        }
        input[at] = (code, wrong.clone());
        let slots = s.type_all(&input);
        let slots = s.cin_without_nasal(&slots);
        let composed = s.engine.composed_text();
        let hit = |f: &Fix| f.start == at && f.to == right;
        let old = s.fixes(&composed, &without_near_code(&slots));
        let new = s.fixes(&composed, &slots);
        before += usize::from(all_fixes(&old).any(hit));
        let found = usize::from(all_fixes(&new).any(hit));
        caught += found;
        by_kind[kind].0 += 1;
        by_kind[kind].1 += found;
        main += usize::from(new.iter().any(|c| hit(&c.fix)));
        done += 1;
    }
    let rate = |x: usize| format!("{x}（{:.1}%）", 100.0 * x as f64 / SAMPLES as f64);
    println!("隨機打錯一個字根 {SAMPLES} 次");
    println!(
        "標出正確的字：加入前 {}，加入後 {}",
        rate(before),
        rate(caught)
    );
    println!("其中不必看另一種改法 {}", rate(main));
    for (name, (n, found)) in KINDS.iter().zip(by_kind) {
        println!(
            "{name}：{found}/{n}（{:.1}%）",
            100.0 * found as f64 / n as f64
        );
    }
}

/// 補救模式：語料中的字隨機打錯一鍵，只取查不到字、沒超過最長碼長（超過的鍵打不進去）的碼，按 Space 後
/// 看正確的字排第幾。碼很短又幾乎排滿的表很難抽到這種碼，所以限制嘗試次數，取不滿就照實印出取得的次數。
#[test]
#[ignore = "需要真實字根表（HIIME_CIN_TABLE）"]
fn rescue_rank_of_one_key_typos() {
    const SAMPLES: usize = 6000;
    const MAX_ATTEMPTS: usize = 100 * SAMPLES;
    let mut s = setup();
    let mut random = random_source();
    let text: Vec<char> = s.corpus.concat().chars().collect();
    let max_len = s.first.keys().map(|c| c.chars().count()).max().unwrap();
    // 每種打錯方式的（次數, 排第 1, 列出的前 9 個中有）；`empty` 是一個字都沒列出來的次數。
    let mut by_kind = [(0, 0, 0); KINDS.len()];
    let mut empty = 0;
    let (mut done, mut attempts) = (0, 0);
    while done < SAMPLES && attempts < MAX_ATTEMPTS {
        attempts += 1;
        let right = text[random(text.len())];
        let Some((kind, code)) = mistype(&s.codes[&right], &s.keys, &mut random) else {
            continue;
        };
        if code.is_empty() || code.chars().count() > max_len || s.first.contains_key(&code) {
            continue;
        }
        s.engine.reset();
        for key in code.chars() {
            s.engine.handle_key(Key::Char(key));
        }
        let listed = s.engine.handle_key(Key::Space).candidates;
        assert!(listed.len() <= 9);
        empty += usize::from(listed.is_empty());
        let rank = listed.iter().position(|c| c.chars().eq([right]));
        let (n, first, found) = &mut by_kind[kind];
        *n += 1;
        *first += usize::from(rank == Some(0));
        *found += usize::from(rank.is_some());
        done += 1;
    }
    println!("嘗試 {attempts} 次，取得 {done} 個樣本（目標 {SAMPLES}）");
    let report = |name: &str, (n, first, found): (usize, usize, usize)| {
        if n == 0 {
            println!("{name}：無有效樣本");
            return;
        }
        let rate = |x: usize| 100.0 * x as f64 / n as f64;
        println!(
            "{name} {n} 次：正確的字排第 1 有 {first}（{:.1}%），前 9 有 {found}（{:.1}%）",
            rate(first),
            rate(found)
        );
    };
    let all = by_kind
        .iter()
        .fold((0, 0, 0), |a, k| (a.0 + k.0, a.1 + k.1, a.2 + k.2));
    report("打錯一鍵後查不到字", all);
    println!("其中沒列出任何字的 {empty}");
    for (name, counts) in KINDS.iter().zip(by_kind) {
        report(name, counts);
    }
}

#[test]
#[ignore = "需要真實字根表（HIIME_CIN_TABLE）"]
fn keystroke_time_on_twenty_chars() {
    let s = setup();
    // 正確與每 5 字錯一字的 20 字句子；錯字隨便換成別的字，讓更多位置要逐一比較候選。
    let right: String = s.corpus.concat().chars().take(20).collect();
    let other: Vec<char> = s.corpus.concat().chars().skip(500).take(20).collect();
    let wrong: String = right
        .chars()
        .enumerate()
        .map(|(i, c)| if i % 5 == 2 { other[i] } else { c })
        .collect();
    let config = Config::parse("[correction]\nenabled = true\nuse_ai = false\n").unwrap();
    let phrases = Arc::new(s.phrases);
    // 兩個句子都送出過：學習紀錄讓更多位置要再只看詞庫判斷一次。
    let store = Arc::new(Mutex::new(LearnStore::in_memory()));
    let session = |engine: Box<dyn Engine>, ime: &str| {
        let mut session = Session::new(engine, ime, config.clone(), None);
        session.set_phrases(phrases.clone());
        session.set_learn_store(store.clone());
        session
    };
    let mut cin = session(Box::new(s.engine), "cin");
    let mut bopomofo = session(Box::new(s.bopomofo), "bopomofo");
    let cases = [("正確", &right), ("錯 4 字", &wrong)];
    let sent = ["", "，送出過"]
        .into_iter()
        .flat_map(|sent| cases.map(|c| (sent, c)));
    for (sent, (name, text)) in sent {
        if !sent.is_empty() {
            let mut store = store.lock().unwrap();
            store.record("前文", text, Signal::Typed, true, 0);
            assert!(
                store
                    .phrases()
                    .contains(&text.chars().skip(16).collect::<String>())
            );
        }
        let keys: Vec<Key> = text
            .chars()
            .flat_map(|c| s.codes[&c].chars().map(Key::Char).chain([Key::Space]))
            .collect();
        time_keys(&format!("字根表{name}{sent}"), &mut cin, &keys);
        let syllables = s.words.syllables(text, &phrases).unwrap();
        let keys: Vec<Key> = syllables.iter().flat_map(|s| bopomofo_keys(s)).collect();
        time_keys(&format!("注音{name}{sent}"), &mut bopomofo, &keys);
    }
}

fn time_keys(name: &str, session: &mut Session, keys: &[Key]) {
    const ROUNDS: usize = 51;
    // 每個按鍵取各輪的中位數，不受其他行程干擾。
    let mut took: Vec<Vec<Duration>> = vec![Vec::new(); keys.len()];
    for _ in 0..ROUNDS {
        for (key, took) in keys.iter().zip(&mut took) {
            let start = Instant::now();
            session.handle_key(*key, Modifiers::default());
            took.push(start.elapsed());
        }
        session.reset();
    }
    let median = took.iter_mut().map(|t| {
        t.sort();
        t[ROUNDS / 2]
    });
    let median: Vec<Duration> = median.collect();
    println!(
        "{name}：第 20 個字上字 {:?}，最慢的按鍵 {:?}",
        median.last().unwrap(),
        median.iter().max().unwrap()
    );
}

/// 加入 ㄣ／ㄥ 不分的候選前後的差別。
#[derive(Default)]
struct Diff {
    total: usize,
    before: usize,
    after: usize,
    /// 加入前有、加入後沒有的。
    lost: usize,
}

impl Diff {
    fn add(&mut self, before: bool, after: bool) {
        self.total += 1;
        self.before += usize::from(before);
        self.after += usize::from(after);
        self.lost += usize::from(before && !after);
    }
}

impl std::fmt::Display for Diff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let rate = |x: usize| 100.0 * x as f64 / self.total as f64;
        write!(
            f,
            "加入前 {}（{:.1}%），加入後 {}（{:.1}%），原本有、現在沒有 {}，共 {}",
            self.before,
            rate(self.before),
            self.after,
            rate(self.after),
            self.lost,
            self.total
        )
    }
}

#[test]
#[ignore = "需要真實字根表（HIIME_CIN_TABLE）"]
fn nasal_false_marks_on_correct_text() {
    let mut s = setup();
    let report = |name: &str, cases: &[(String, Vec<Choice>, Vec<Choice>)]| {
        // 有任何標示的片段，以及逐個修正（同一個位置改成同一個字）。
        let (mut marked, mut lost, mut added) = (Diff::default(), Vec::new(), Vec::new());
        for (text, old, new) in cases {
            marked.add(!old.is_empty(), !new.is_empty());
            let only_in = |a: &[Choice], b: &[Choice]| -> Vec<String> {
                all_fixes(a)
                    .filter(|f| !all_fixes(b).any(|g| (g.start, &g.to) == (f.start, &f.to)))
                    .map(|f| format!("{text}：{}→{}", f.from, f.to))
                    .collect()
            };
            lost.extend(only_in(old, new));
            added.extend(only_in(new, old));
        }
        println!("{name}被標示的片段：{marked}");
        println!("新增的修正 {}：{}", added.len(), added.join("、"));
        println!("消失的修正 {}：{}", lost.len(), lost.join("、"));
    };
    let mut cin = Vec::new();
    for text in s.corpus.clone() {
        let slots = s.type_all(&s.input(&text));
        let old = s.fixes(&text, &s.cin_without_nasal(&slots));
        let new = s.fixes(&text, &slots);
        cin.push((text, old, new));
    }
    report("字根表", &cin);
    let mut bopomofo = Vec::new();
    for (text, syllables) in s.bopomofo_corpus() {
        let (_, slots) = s.type_bopomofo(&syllables);
        let old = s.fixes(&text, &s.bopomofo_without_nasal(&slots, &syllables));
        let new = s.fixes(&text, &slots);
        bopomofo.push((text, old, new));
    }
    report("注音", &bopomofo);
}

/// 正確片段都送出過時，還會標的都是只看詞庫也很確定的。
#[test]
#[ignore = "需要真實字根表（HIIME_CIN_TABLE）"]
fn false_marks_after_learning() {
    let mut s = setup();
    let mut learned = PhraseSet::default();
    for text in &s.corpus {
        learned.add(text);
    }
    let mut cin = Vec::new();
    for text in s.corpus.clone() {
        let slots = s.type_all(&s.input(&text));
        cin.push((text, slots));
    }
    let mut bopomofo = Vec::new();
    for (text, syllables) in s.bopomofo_corpus() {
        let (_, slots) = s.type_bopomofo(&syllables);
        bopomofo.push((text, slots));
    }
    for (name, cases) in [("字根表", cin), ("注音", bopomofo)] {
        let (mut before, mut after, mut samples) = (0, 0, Vec::new());
        for (text, slots) in &cases {
            before += usize::from(!s.fixes(text, slots).is_empty());
            let found = s.fixes_with(text, slots, &learned);
            after += usize::from(!found.is_empty());
            samples.extend(
                all_fixes(&found)
                    .filter(|f| !is_near_code(slots, f))
                    .map(|f| format!("{text}：{}→{}", f.from, f.to)),
            );
        }
        println!(
            "{name} {} 個片段，被標示：沒有學習紀錄 {before}，都送出過 {after}",
            cases.len()
        );
        println!(
            "其中不是差一個字根的 {}：{}",
            samples.len(),
            samples.join("、")
        );
    }
}

/// 隨機把一個字換成 ㄣ／ㄥ 相混、其他近音或同音的字，看標不標得出正確的字。注音換的是音節；同音字
/// 由組句決定，不測。
#[test]
#[ignore = "需要真實字根表（HIIME_CIN_TABLE）"]
fn nasal_catch_rate() {
    const SAMPLES: usize = 3000;
    let mut s = setup();
    let mut random = random_source();
    for name in ["ㄣ／ㄥ 不分", "其他近音", "同音"] {
        let (mut diff, mut learned) = (Diff::default(), 0);
        while diff.total < SAMPLES {
            let text = s.corpus[random(s.corpus.len())].clone();
            let mut input = s.input(&text);
            let at = random(input.len());
            let right = input[at].1.clone();
            let slot = [FixSlot {
                start: 0,
                text: right.clone(),
                alts: s.homophones.alts(&right),
            }];
            let near = &s.cin_without_nasal(&slot)[0].alts;
            // 只換成碼的第一個字，用 Space 就會打出來的。
            let mut wrong: Vec<(String, String)> = slot[0]
                .alts
                .iter()
                .filter(|a| match name {
                    "同音" => a.kind == AltKind::Homophone,
                    "其他近音" => a.kind == AltKind::NearHomophone && near.contains(a),
                    _ => !near.contains(a),
                })
                .filter_map(|a| {
                    let code = s.codes.get(&a.text.chars().next()?)?;
                    (s.first[code] == a.text).then(|| (code.clone(), a.text.clone()))
                })
                .collect();
            // 分數相同的候選順序每次執行不一定一樣，排序後抽到的才會相同。
            wrong.sort();
            if wrong.is_empty() {
                continue;
            }
            input[at] = wrong[random(wrong.len())].clone();
            let slots = s.type_all(&input);
            let composed = s.engine.composed_text();
            let hit = |found: &[Choice]| all_fixes(found).any(|f| f.start == at && f.to == right);
            diff.add(
                hit(&s.fixes(&composed, &s.cin_without_nasal(&slots))),
                hit(&s.fixes(&composed, &slots)),
            );
            learned += usize::from(hit(&s.fixes_with(&composed, &slots, &sent(&composed))));
        }
        println!("字根表，{name}：{diff}；錯的句子送出過 {learned}");
    }
    let corpus = s.bopomofo_corpus();
    for name in ["ㄣ／ㄥ 不分", "其他近音"] {
        let (mut diff, mut learned) = (Diff::default(), 0);
        while diff.total < SAMPLES {
            let (text, right) = &corpus[random(corpus.len())];
            let at = random(right.len());
            let mut wrong: Vec<String> = match name {
                "其他近音" => near_syllables(&right[at]),
                _ => swap_nasal(&right[at]).into_iter().collect(),
            };
            wrong.retain(|w| s.words.by_reading.contains_key(w));
            if wrong.is_empty() {
                continue;
            }
            let mut syllables = right.clone();
            syllables[at] = wrong[random(wrong.len())].clone();
            let (composed, slots) = s.type_bopomofo(&syllables);
            // 又音等原因，換了音節仍組成原來的句子：沒有打錯。
            if composed == *text {
                continue;
            }
            // 改完整句和原本一樣才算標出正確的字；組句時連帶變掉的其他字也要回來。
            let hit = |found: &[Choice]| {
                all_fixes(found).any(|f| {
                    let end = f.start + f.from.chars().count();
                    let head = composed.chars().take(f.start);
                    let tail = composed.chars().skip(end);
                    head.chain(f.to.chars()).chain(tail).eq(text.chars())
                })
            };
            diff.add(
                hit(&s.fixes(&composed, &s.bopomofo_without_nasal(&slots, &syllables))),
                hit(&s.fixes(&composed, &slots)),
            );
            learned += usize::from(hit(&s.fixes_with(&composed, &slots, &sent(&composed))));
        }
        println!("注音，{name}：{diff}；錯的句子送出過 {learned}");
    }
}
