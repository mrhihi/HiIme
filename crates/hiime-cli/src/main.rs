//! 在終端機試打 HiIme 引擎：
//!
//! ```text
//! hiime-cli bopomofo --dict data/bpmf/mcbopomofo-data.txt --keys "su3cl3 "
//! hiime-cli cin --table tests/fixtures/toy.cin --keys "ab "
//! hiime-cli suggest --config config.example.toml --ime bopomofo --app test --context "今天天氣很好，我們"
//! ```
//!
//! `--keys` 中的一般字元照字送出，空白是 Space；特殊鍵寫成 `<enter>`、`<bs>`、`<esc>`、
//! `<tab>`、`<left>`、`<right>`、`<up>`、`<down>`，依索引（從 0 起）選候選寫成 `<sel:N>`。
//! 每個按鍵印一行引擎回應，最後印出已送出與仍在組字中的文字。
//!
//! `suggest` 依設定檔解析（輸入法, App）對應的 AI profile，送出一次續寫請求，印出排序後的分段建議。

use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use hiime_core::ai::{CompletionRequest, build_provider, rank::rank};
use hiime_core::config::Config;
use hiime_core::engine::bopomofo::{BopomofoEngine, Dictionary};
use hiime_core::engine::cin::{CinEngine, CinTable};
use hiime_core::engine::{Engine, Key};

const USAGE: &str = "用法：
  hiime-cli bopomofo --dict <詞庫路徑> --keys <按鍵序列>
  hiime-cli cin --table <.cin 路徑> --keys <按鍵序列>
  hiime-cli suggest --config <設定檔> --ime <輸入法> --app <App 識別> --context <上下文> [--preedit <組字中文字>]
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
    if mode == "suggest" {
        let config_path = take("--config")?;
        let ime = take("--ime")?;
        let app = take("--app")?;
        let context = take("--context")?;
        let preedit = take("--preedit").unwrap_or_default();
        check_no_extra(&flags)?;
        return suggest(&config_path, &ime, &app, context, preedit);
    }
    let data = match mode.as_str() {
        "bopomofo" => take("--dict")?,
        "cin" => take("--table")?,
        _ => return Err(format!("不認得的子命令：{mode}")),
    };
    let keys = parse_keys(&take("--keys")?)?;
    check_no_extra(&flags)?;
    let path = Path::new(&data);
    let mut engine: Box<dyn Engine> = if mode == "bopomofo" {
        Box::new(BopomofoEngine::new(
            Dictionary::load(path).map_err(|e| format!("無法載入詞庫 {data}：{e}"))?,
        ))
    } else {
        Box::new(CinEngine::new(
            CinTable::load(path).map_err(|e| format!("無法載入字根表 {data}：{e}"))?,
        ))
    };
    let mut committed = String::new();
    let mut preedit = String::new();
    for key in keys {
        let r = engine.handle_key(key);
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
        }
        println!("{line}");
    }
    println!("已送出：「{committed}」 組字中：「{preedit}」");
    Ok(())
}

fn check_no_extra(flags: &HashMap<&str, String>) -> Result<(), String> {
    match flags.keys().next() {
        Some(flag) => Err(format!("不認得的參數：{flag}")),
        None => Ok(()),
    }
}

/// 依設定送出一次續寫請求，印出排序後的建議（分段以「｜」分隔）。
fn suggest(
    config_path: &str,
    ime: &str,
    app: &str,
    context: String,
    preedit: String,
) -> Result<(), String> {
    let config = Config::load(Path::new(config_path))
        .map_err(|e| format!("無法載入設定檔 {config_path}：{e}"))?;
    let (name, profile) = config
        .resolve(ime, app)
        .map_err(|e| format!("不使用 AI：{e}"))?;
    let provider = build_provider(profile).map_err(|e| e.to_string())?;
    let req = CompletionRequest {
        context: context.clone(),
        preedit,
        n: profile.candidates,
        length: profile.length,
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
    let ranked = rank(
        result,
        &context,
        profile.length,
        profile.min_confidence,
        &[],
    );
    if ranked.is_empty() {
        println!("（沒有建議）");
    }
    for (i, chunks) in ranked.iter().enumerate() {
        println!("{}. {}", i + 1, chunks.join("｜"));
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
