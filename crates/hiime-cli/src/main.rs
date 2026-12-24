//! 在終端機試打 HiIme 引擎：
//!
//! ```text
//! hiime-cli bopomofo --dict data/bpmf/mcbopomofo-data.txt --keys "su3cl3 "
//! hiime-cli cin --table tests/fixtures/toy.cin --keys "ab "
//! hiime-cli cin --table tests/fixtures/toy.cin --buffered true --dict tests/fixtures/toy-phrases.txt --keys "a c <tab><enter><enter>"
//! hiime-cli bopomofo --dict data/bpmf/mcbopomofo-data.txt --words-dir data/words --words my-words.txt --keys "w96su6"
//! hiime-cli suggest --config config.example.toml --ime bopomofo --app test --context "我們明天去"
//! ```
//!
//! `--keys` 中的一般字元照字送出，空白是 Space；特殊鍵寫成 `<enter>`、`<bs>`、`<esc>`、
//! `<tab>`、`<left>`、`<right>`、`<up>`、`<down>`，依索引（從 0 起）選候選寫成 `<sel:N>`。
//! 每個按鍵印一行回應，最後印出已送出與仍在組字中的文字。
//!
//! 打字經過工作階段（不接 AI）。有 `--dict` 時每個按鍵印出關聯字詞清單 `關聯=會議[室] 會議[記錄]`
//! （方括號內是要補上的部分）。開啟本機錯字修正：詞語取自 `--dict` 的詞庫（`cin` 可省略，省略時沒有詞語），
//! 有修正標示時印出 `標示=原字→修正@位置`（另一種改法接在 `／` 後，Tab 選到的加 `*`，
//! 常修正的錯字加 `(常錯)`），自動改過的字印出 `已改=原字→改成@位置`；
//! Tab 選修正、Enter 套用。`cin` 的 `--buffered true` 開啟整段組字。
//!
//! 選過的字在同一次執行中會計次（只放記憶體），常選的字取代第一個候選時印出 `預設=丙`。
//!
//! `--words-dir` 是內建詞語目錄（內建詞語、拒收清單與簡體字，見 [`hiime_core::words`]），`--words` 是
//! 使用者詞語檔；兩者都可省略，詞語加進 `--dict` 的詞庫。
//!
//! `suggest` 依設定檔解析（輸入法, App）對應的 AI profile，送出一次關聯字詞請求，印出過濾後的詞。
//! `--dict`、`--words-dir`、`--words` 可省略，和打字時一樣：有詞庫就判斷 1 個字的回聲，
//! 有內建詞語目錄就濾掉簡體字與大陸用語。

use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use std::sync::Arc;

use hiime_core::ai::{CompletionRequest, build_provider, clean_candidates};
use hiime_core::assoc::AssocIndex;
use hiime_core::config::Config;
use hiime_core::correct::PhraseSet;
use hiime_core::engine::bopomofo::{BopomofoEngine, Dictionary, Homophones, USER_WORD_SCORE};
use hiime_core::engine::cin::{CinEngine, CinTable};
use hiime_core::engine::{Engine, Key};
use hiime_core::session::{Modifiers, Session};
use hiime_core::words::{WordFilter, WordList};

const USAGE: &str = "用法：
  hiime-cli bopomofo --dict <詞庫路徑> [--words-dir <內建詞語目錄>] [--words <使用者詞語檔>] --keys <按鍵序列>
  hiime-cli cin --table <.cin 路徑> [--buffered true] [--dict <詞庫路徑>] [--words-dir <內建詞語目錄>] [--words <使用者詞語檔>] --keys <按鍵序列>
  hiime-cli suggest --config <設定檔> --ime <輸入法> --app <App 識別> --context <上下文> [--preedit <組字中文字>] [--dict <詞庫路徑>] [--words-dir <內建詞語目錄>] [--words <使用者詞語檔>]
特殊鍵：空白=Space、<enter> <bs> <esc> <tab> <left> <right> <up> <down> <sel:N>";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("{msg}\n\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let (mode, rest) = args.split_first().ok_or("缺少子命令")?;
    let mut flags = HashMap::new();
    let mut it = rest.iter();
    while let Some(flag) = it.next() {
        let value = it.next().ok_or(format!("{flag} 缺少值"))?;
        flags.insert(flag.as_str(), value.clone());
    }
    let mut take = |name: &str| flags.remove(name).ok_or(format!("缺少 {name}"));
    if !matches!(mode.as_str(), "bopomofo" | "cin" | "suggest") {
        return Err(format!("不認得的子命令：{mode}"));
    }
    let dict_path = if mode == "bopomofo" {
        Some(take("--dict")?)
    } else {
        take("--dict").ok()
    };
    let (dict, filter) = load_dict(dict_path, take("--words-dir").ok(), take("--words").ok())?;
    let assoc = dict.as_ref().map(AssocIndex::from_dictionary);
    if mode == "suggest" {
        let config_path = take("--config")?;
        let ime = take("--ime")?;
        let app = take("--app")?;
        let context = take("--context")?;
        let preedit = take("--preedit").unwrap_or_default();
        check_no_extra(&flags)?;
        let assoc = assoc.unwrap_or_default();
        return suggest(&config_path, &ime, &app, context, preedit, &assoc, &filter);
    }
    let phrases = dict.as_ref().map(PhraseSet::from_dictionary);
    let homophones = dict
        .as_ref()
        .map(|d| std::sync::Arc::new(Homophones::from_dictionary(d)));
    let engine: Box<dyn Engine> = match dict {
        Some(dict) if mode == "bopomofo" => Box::new(BopomofoEngine::new(dict)),
        _ => {
            let table = take("--table")?;
            let buffered = match take("--buffered").as_deref() {
                Ok("true") => true,
                Ok("false") | Err(_) => false,
                Ok(other) => return Err(format!("--buffered 只能是 true 或 false：{other}")),
            };
            Box::new(
                CinEngine::new(
                    CinTable::load(Path::new(&table))
                        .map_err(|e| format!("無法載入字根表 {table}：{e}"))?,
                )
                .buffered(buffered)
                .homophones(homophones),
            )
        }
    };
    let keys = parse_keys(&take("--keys")?)?;
    check_no_extra(&flags)?;
    let mut config = Config::default();
    config.correction.enabled = true;
    config.correction.use_ai = false;
    let mut session = Session::new(engine, mode, config, None);
    if let Some(phrases) = phrases {
        session.set_phrases(Arc::new(phrases));
    }
    if let Some(assoc) = assoc {
        session.set_assoc(Arc::new(assoc));
    }
    let mut committed = String::new();
    let mut preedit = String::new();
    for key in keys {
        let s = session.handle_key(key, Modifiers::default());
        let r = &s.engine;
        committed.push_str(&r.commit);
        if r.consumed {
            preedit = r.preedit.clone();
        }
        let mut line = format!("{key:?}: ");
        if !r.consumed {
            line.push_str("（未處理，交給 App）");
        } else {
            line.push_str(&format!("preedit=「{}」 cursor={}", r.preedit, r.cursor));
            if !r.commit.is_empty() {
                line.push_str(&format!(" commit=「{}」", r.commit));
            }
            if !r.candidates.is_empty() {
                line.push_str(&format!(" 候選={}", r.candidates.join(" ")));
            }
            if s.default_candidate > 0 {
                line.push_str(&format!(" 預設={}", r.candidates[s.default_candidate]));
            }
            let show = |m: &hiime_core::session::Mark, index: usize| {
                let from: String = r.preedit.chars().skip(m.start).take(m.len).collect();
                let star = if s.fix_selected == Some(index) {
                    "*"
                } else {
                    ""
                };
                let habit = if m.habit { "(常錯)" } else { "" };
                format!("{star}{from}→{}@{}{habit}", m.to, m.start)
            };
            for a in &s.auto {
                let now: String = r.preedit.chars().skip(a.start).take(a.len).collect();
                line.push_str(&format!(" 已改={}→{now}@{}", a.from, a.start));
            }
            let mut index = 0;
            for m in &s.marks {
                line.push_str(&format!(" 標示={}", show(m, index)));
                index += 1;
                if let Some(alt) = &m.alt {
                    line.push_str(&format!("／{}", show(alt, index)));
                    index += 1;
                }
            }
        }
        if !s.suggestions.is_empty() {
            line.push_str(" 關聯=");
            let list: Vec<String> = s
                .suggestions
                .iter()
                .map(|i| format!("{}[{}]", i.typed, i.text))
                .collect();
            line.push_str(&list.join(" "));
        }
        println!("{line}");
    }
    println!("已送出：「{committed}」 組字中：「{preedit}」");
    Ok(())
}

/// 載入注音詞庫並加進詞語檔的詞（沒給詞庫時是 `None`），以及詞語過濾（沒給內建詞語目錄時是空的）。略過的詞語印到 stderr。
fn load_dict(
    dict_path: Option<String>,
    words_dir: Option<String>,
    user_path: Option<String>,
) -> Result<(Option<Dictionary>, WordFilter), String> {
    let read_error = |path: &str, e: std::io::Error| format!("無法讀取 {path}：{e}");
    let (filter, builtin) = match &words_dir {
        Some(dir) => {
            let filter = WordFilter::load(Path::new(dir)).map_err(|e| read_error(dir, e))?;
            let builtin =
                WordList::load_builtin(Path::new(dir), &filter).map_err(|e| read_error(dir, e))?;
            (filter, builtin)
        }
        None => Default::default(),
    };
    let user = match &user_path {
        Some(path) => WordList::load(Path::new(path), &filter).map_err(|e| read_error(path, e))?,
        None => WordList::default(),
    };
    for (word, skip) in builtin.skipped.iter().chain(&user.skipped) {
        eprintln!("略過詞語：{word}（{skip}）");
    }
    let Some(path) = dict_path else {
        return Ok((None, filter));
    };
    let mut dict =
        Dictionary::load(Path::new(&path)).map_err(|e| format!("無法載入詞庫 {path}：{e}"))?;
    dict.add_words(&user, USER_WORD_SCORE);
    dict.add_candidate_words(&builtin);
    Ok((Some(dict), filter))
}

fn check_no_extra(flags: &HashMap<&str, String>) -> Result<(), String> {
    match flags.keys().next() {
        Some(flag) => Err(format!("不認得的參數：{flag}")),
        None => Ok(()),
    }
}

/// 依設定送出一次關聯字詞請求，印出過濾後的詞。
fn suggest(
    config_path: &str,
    ime: &str,
    app: &str,
    context: String,
    preedit: String,
    assoc: &AssocIndex,
    filter: &WordFilter,
) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))
        .map_err(|e| format!("無法載入設定檔 {config_path}：{e}"))?;
    let (name, profile) = config
        .resolve(ime, app)
        .map_err(|e| format!("不使用 AI：{e}"))?;
    let provider = build_provider(profile).map_err(|e| e.to_string())?;
    let typed = format!("{context}{preedit}");
    let req = CompletionRequest {
        background: String::new(),
        context,
        preedit,
        n: profile.candidates,
        examples: Vec::new(),
    };
    println!(
        "profile：{name}（{:?} {}）",
        profile.provider, profile.model
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let timeout = Duration::from_millis(profile.timeout_ms);
    let result = runtime
        .block_on(async { tokio::time::timeout(timeout, provider.complete(req)).await })
        .map_err(|_| format!("AI 請求逾時（{} ms）", profile.timeout_ms))?
        .map_err(|e| e.to_string())?;
    let words = clean_candidates(result, &typed, assoc, filter);
    if words.is_empty() {
        println!("（沒有關聯詞）");
    }
    for (i, word) in words.iter().take(profile.candidates).enumerate() {
        println!("{}. {word}", i + 1);
    }
    Ok(())
}

fn parse_keys(s: &str) -> Result<Vec<Key>, String> {
    let mut keys = Vec::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        keys.push(match c {
            ' ' => Key::Space,
            '<' => {
                let name: String = chars.by_ref().take_while(|&c| c != '>').collect();
                match name.as_str() {
                    "enter" => Key::Enter,
                    "bs" => Key::Backspace,
                    "esc" => Key::Esc,
                    "tab" => Key::Tab,
                    "left" => Key::Left,
                    "right" => Key::Right,
                    "up" => Key::Up,
                    "down" => Key::Down,
                    _ if name.starts_with("sel:") => Key::Select(
                        name[4..]
                            .parse()
                            .map_err(|_| format!("<{name}> 的索引不是數字"))?,
                    ),
                    _ => return Err(format!("不認得的特殊鍵：<{name}>")),
                }
            }
            c => Key::Char(c),
        });
    }
    Ok(keys)
}
